//! Vela Runtime —— 在用户态内核中运行 aarch64 ELF（静态或动态）。
//! 设置 VELA_ROOTFS 可把 guest 的 / 重定向到发行版 rootfs 目录。
//! 多进程：协作轮转队列；多线程：CLONE_VM 后同进程多 Cpu 绿线程（共享内存，
//! syscall 边界 / futex / 信号处切换）。

use std::fs;
use std::path::PathBuf;

struct Task {
    proc: Box<vela_kernel::Process>,
    cpus: Vec<vela_cpu::Cpu>,
}

mod native;

fn install_syscall(p: &vela_kernel::Process, cpu: &mut vela_cpu::Cpu) {
    let ptr = p as *const vela_kernel::Process as *mut vela_kernel::Process;
    cpu.syscall = Some(Box::new(move |c: &mut vela_cpu::Cpu, _num| {
        let r = unsafe { (*ptr).syscall(c) };
        if std::env::var("VELA_SYSTRACE").is_ok() {
            std::eprintln!("[ret] n={} ret={:#x}", c.x[8], r);
        }
        r
    }));
}

fn install_fault(p: &vela_kernel::Process, cpu: &mut vela_cpu::Cpu) {
    let ptr = p as *const vela_kernel::Process as *mut vela_kernel::Process;
    cpu.fault_cb = Some(Box::new(move |c: &mut vela_cpu::Cpu, addr: u64| {
        unsafe { (*ptr).on_cpu_fault(c, addr) }
    }));
}

fn snap_cpu(s: &vela_kernel::ForkSnap) -> vela_cpu::Cpu {
    let mut c = vela_cpu::Cpu::new(s.pc, s.sp);
    c.x = s.x;
    c.n = s.n; c.z = s.z; c.c = s.c; c.v = s.v;
    c.q = s.q;
    c.tpidr = s.tpidr;
    c
}

fn main() {
    let dbg = std::env::var("VELA_DEBUG").is_ok();
    let args: Vec<String> = std::env::args().collect();
    if args.len() < 2 {
        eprintln!("usage: vela <aarch64-elf> [args...]   (VELA_ROOTFS=<dir> 跑发行版)");
        std::process::exit(2);
    }
    if dbg { eprintln!("[vela] rootfs={:?} guest={:?}", std::env::var("VELA_ROOTFS").unwrap_or_default(), args[1]); }
    let elf = fs::read(&args[1]).unwrap_or_else(|e| { eprintln!("[vela] read ELF {} failed: {}", args[1], e); std::process::exit(3); });
    let guest_argv: Vec<String> = args[1..].to_vec();

    let root = std::env::var("VELA_ROOTFS")
        .map(PathBuf::from)
        .unwrap_or_else(|_| PathBuf::from("/"));
    let mut guest_env: Vec<String> = std::env::vars()
        .filter(|(k, _)| k != "_" && !k.starts_with("VELA_") && !k.starts_with("LD_") && k != "LD_PRELOAD")
        // 可选 fixup 注入（VELA_NET_FIXUP=1 时启用）
        .chain(std::env::var("VELA_NET_FIXUP").map(|_| ("LD_PRELOAD".to_string(), "/lib/fixups.so".to_string())).ok())
        .map(|(k, v)| format!("{}={}", k, v))
        .collect();
    if let Ok(e) = std::env::var("VELA_ENV") {
        for kv in e.split(';') { if !kv.is_empty() { guest_env.push(kv.to_string()); } }
    }
    let proc = vela_kernel::Process::spawn_root(&elf, &guest_argv, &guest_env, &root);
    if std::env::var("VELA_NATIVE").is_ok() {
        let rc = native::run_native(Box::new(proc));
        std::process::exit((rc & 0xff) as i32);
    }
    let bp = Box::new(proc);
    let mut cpu = vela_cpu::Cpu::new(bp.entry, bp.stack_top);
    install_syscall(&bp, &mut cpu);
    install_fault(&bp, &mut cpu);
    let mut tasks = vec![Task { proc: bp, cpus: vec![cpu] }];
    let mut root_exit: i64 = -1;
    let mut spin: u32 = 0;

    // 协作轮转：每个进程的所有线程各跑一段；阻塞者跳过。
    // pending 在 run 之后排空：本轮 clone/fork 出的实体下一轮就能跑，
    // 入队本身算"有进展"，避免刚 fork+阻塞就被误判死锁。
    while !tasks.is_empty() {
        let mut progressed = false;
        let mut finished: Vec<usize> = vec![];
        let mut new_tasks: Vec<Task> = vec![];

        for ti in 0..tasks.len() {
            let t = &mut tasks[ti];
            let mut dead_cpus: Vec<usize> = vec![];
            let mut task_done = false;
            let n_cpus = t.cpus.len();
            if t.proc.dead { finished.push(ti); continue; }
            for j in 0..n_cpus {
                if t.proc.dead { break; }
                let code = {
                    let Task { proc, cpus } = &mut *t;
                    cpus[j].run(&mut proc.mem)
                };
                if code == i64::MIN {
                    continue; // 阻塞（futex/wait4/read），先跑别的
                }
                progressed = true;
                if code == -3 {
                    dead_cpus.push(j); // 线程退出
                    continue;
                }
                // 进程退出（EXIT_GROUP 或最后线程）
                if t.proc.pid == 1 {
                    root_exit = code;
                }
                task_done = true;
                break;
            }
            for j in dead_cpus.into_iter().rev() {
                t.cpus.remove(j);
            }
            if task_done {
                finished.push(ti);
                continue;
            }
            let pend_t = std::mem::take(&mut t.proc.thread_pending);
            for sp in pend_t {
                progressed = true;
                let mut c = snap_cpu(&sp.snap);
                c.tid = sp.tid;
                install_syscall(&t.proc, &mut c);
                install_fault(&t.proc, &mut c);
                t.cpus.push(c);
            }
            let pend_f = std::mem::take(&mut t.proc.fork_pending);
            for (cp, snap) in pend_f {
                progressed = true;
                let bp = Box::new(cp); // 先 Box 固定地址，再装闭包，防移动悬垂
                let mut c = snap_cpu(&snap);
                install_syscall(&bp, &mut c);
            install_fault(&bp, &mut c);
                new_tasks.push(Task { proc: bp, cpus: vec![c] });
            }
        }

        for ti in finished.into_iter().rev() {
            tasks.remove(ti);
        }
        tasks.extend(new_tasks);

        if !progressed {
            spin += 1;
            // 管道等瞬时让出（EAGAIN）可能连续若干轮无进展，给足重试机会
            if spin > 10000 {
                // 全部阻塞：无活实体时，把阻塞的管道读视作 EOF（写端进程已死）
                let any_alive = tasks.iter().any(|t| !t.proc.dead && t.cpus.iter().any(|c| !c.was_blocked));
                if !any_alive {
                    for t in tasks.iter_mut() {
                        if t.proc.dead { continue; }
                        for c in t.cpus.iter_mut() {
                            if c.was_blocked { t.proc.force_eof = true; }
                        }
                    }
                    spin = 0;
                    continue;
                }
                eprintln!("vela: deadlock — 所有进程/线程阻塞");
                std::process::exit(1);
            }
            continue;
        }
        spin = 0;
    }
    std::process::exit(root_exit.clamp(0, 255) as i32);
}
