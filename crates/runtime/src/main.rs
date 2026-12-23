//! Vela Runtime —— 在用户态内核中运行 aarch64 ELF（静态或动态）。
//! 设置 VELA_ROOTFS 可把 guest 的 / 重定向到发行版 rootfs 目录。
//! 支持多进程：fork 出的子进程与父进程协作调度（阻塞时让出，退出码经内核共享表传递）。

use std::fs;
use std::path::PathBuf;

struct Task {
    proc: Box<vela_kernel::Process>,
    cpu: vela_cpu::Cpu,
}

fn make_task(p: Box<vela_kernel::Process>, cpu: vela_cpu::Cpu) -> Task {
    let ptr = &*p as *const vela_kernel::Process as *mut vela_kernel::Process;
    let mut cpu = cpu;
    cpu.syscall = Some(Box::new(move |c: &mut vela_cpu::Cpu, _num| {
        unsafe { (*ptr).syscall(c) }
    }));
    Task { proc: p, cpu }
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
    let args: Vec<String> = std::env::args().collect();
    if args.len() < 2 {
        eprintln!("usage: vela <aarch64-elf> [args...]   (VELA_ROOTFS=<dir> 跑发行版)");
        std::process::exit(2);
    }
    let elf = fs::read(&args[1]).expect("read ELF");
    let guest_argv: Vec<String> = args[1..].to_vec();

    let root = std::env::var("VELA_ROOTFS")
        .map(PathBuf::from)
        .unwrap_or_else(|_| PathBuf::from("/"));
    let proc = vela_kernel::Process::spawn_root(&elf, &guest_argv, &[], &root);
    let cpu = vela_cpu::Cpu::new(proc.entry, proc.stack_top);
    let mut tasks = vec![make_task(Box::new(proc), cpu)];
    let mut root_exit: i64 = -1;

    // 协作轮转调度：队首进程跑到退出或阻塞；阻塞者放回队尾
    while !tasks.is_empty() {
        let mut progressed = false;
        let mut enqueued = 0usize;
        let n = tasks.len();
        for _ in 0..n {
            let mut t = tasks.remove(0);
            let code = {
                let Task { proc, cpu } = &mut t;
                cpu.run(&mut proc.mem)
            };
            // fork 出的子进程先入队（无论本进程是否阻塞）
            let pend = std::mem::take(&mut t.proc.fork_pending);
            for (cp, snap) in pend {
                if std::env::var("VELA_SYSTRACE").is_ok() {
                    eprintln!("[rt] enqueue child pid={}", cp.pid);
                }
                let c2 = snap_cpu(&snap);
                enqueued += 1;
                tasks.push(make_task(Box::new(cp), c2));
            }
            if code == i64::MIN {
                tasks.push(t); // 阻塞（如 wait4 等子进程），放回队尾
                continue;
            }
            progressed = true;
            if std::env::var("VELA_SYSTRACE").is_ok() {
                eprintln!("[rt] proc pid={} exited code={}", t.proc.pid, code);
            }
            if t.proc.pid == 1 {
                root_exit = code;
            }
        }
        if !progressed && enqueued == 0 {
            eprintln!("vela: deadlock — 所有进程阻塞且无子进程可运行");
            std::process::exit(1);
        }
    }
    std::process::exit(root_exit.clamp(0, 255) as i32);
}
