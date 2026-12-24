//! 原生直调执行（路线①最高优先级）：
//! guest ISA == 宿主 ISA（arm64）时，guest 代码不加翻译直接在宿主上跑。
//! - guest 内存映射为宿主同地址 RWX 内存（guest VA == host VA）
//! - guest 的 `svc #0` 在 EL0 触发 SIGILL → 信号处理器取 ucontext 寄存器
//!   → 调用户态内核 Process::syscall → 回写寄存器、pc+=4 → 返回继续
//! - 退出：exit/exit_group syscall 后 longjmp 回 runtime
//!
//! 仅 target_arch = "aarch64" 编译有效；x86-64 宿主为空实现（回退解释器）。
//! qemu 验证方式：qemu-aarch64 -B 0x100000000 -R 0x8000000000（腾出 0x40000000）

#![allow(dead_code)]

#[cfg(target_arch = "aarch64")]
mod a64 {
    use std::sync::atomic::{AtomicI64, AtomicPtr, AtomicU64, Ordering};

    // ---------- guest VA 布局（与 kernel 常量一致） ----------
    pub const R_LOW: (u64, u64) = (0x400000, 0x3ec00000); // 非 PIE ELF 低地址 + 信号蹦床 + 哨兵
    pub const R_INTERP: (u64, u64) = (0x3f00_0000, 16 << 20); // 动态链接器
    pub const R_MEM: (u64, u64) = (0x4000_0000, 0x1_0000_0000); // ELF+brk 1GB
    pub const R_MMAP: (u64, u64) = (0x7b0000000, 4 << 30); // mmap 区 4GB（MMAP_TOP 0x7f0000000 之下）
    pub const R_STACK: (u64, u64) = (0x7f0000000, 256 << 20); // 栈区（STACK_TOP 0x7ffff0000）

    // ---------- glibc ucontext_t (aarch64) 偏移 ----------
    // aarch64 kernel ucontext: uc_flags(8)+uc_link(8)+uc_stack(24)+uc_sigmask(128) = 168
    const UC_MCONTEXT: usize = 176;
    const MC_REGS: usize = 8; // regs[31]
    const MC_SP: usize = 8 + 31 * 8;
    const MC_PC: usize = MC_SP + 8;

    extern "C" {
        fn sigaction(signum: i32, act: *const SigAction, old: *mut SigAction) -> i32;
        fn setjmp(env: *mut u64) -> i32;
        fn longjmp(env: *mut u64, val: i32) -> !;
        fn vela_native_enter(x0_sentinel: u64, x1_entry: u64, x2_sp: u64);
    }

    // glibc aarch64: struct sigaction { handler(8) sa_mask(128) sa_flags(4)+pad sa_restorer(8) }
    #[repr(C)]
    pub struct SigAction {
        pub sa_handler: u64,
        pub sa_mask: [u64; 16],
        pub sa_flags: i32,
        pub sa_restorer: u64,
    }

    static PROC: AtomicPtr<vela_kernel::Process> = AtomicPtr::new(std::ptr::null_mut());
    static JB: AtomicPtr<u64> = AtomicPtr::new(std::ptr::null_mut());
    static EXIT: AtomicI64 = AtomicI64::new(-1);
    static VELA_TP: AtomicU64 = AtomicU64::new(0);
    static GUEST_TP: AtomicU64 = AtomicU64::new(0);
    static TP_SWAPPED: AtomicI64 = AtomicI64::new(0);

    fn mrs_tpidr() -> u64 { unsafe { let v: u64; core::arch::asm!("mrs {}, tpidr_el0", out(reg) v); v } }
    fn msr_tpidr(v: u64) { unsafe { core::arch::asm!("msr tpidr_el0, {}", in(reg) v); } }
    // 信号进入 guest 上下文：guest 的 tpidr_el0 覆盖了 vela 自己的 TLS 指针。
    // handler 里的 Rust/libc 代码（errno、Rust TLS）必须用 vela 的 tp，
    // 处理完再换回 guest 的 tp（tp 不在 ucontext 里，返回时内核不恢复）。
    fn tp_enter() {
        let vt = VELA_TP.load(Ordering::SeqCst);
        if vt == 0 { return; }
        let cur = mrs_tpidr();
        if cur != vt {
            if GUEST_TP.load(Ordering::SeqCst) == 0 { GUEST_TP.store(cur, Ordering::SeqCst); }
            msr_tpidr(vt);
            TP_SWAPPED.store(1, Ordering::SeqCst);
        }
    }
    fn tp_leave() {
        if TP_SWAPPED.swap(0, Ordering::SeqCst) == 1 {
            msr_tpidr(GUEST_TP.load(Ordering::SeqCst));
        }
    }

    // 入场蹦床：换栈跳入 guest，永不返回（longjmp 退出）
    core::arch::global_asm!(
        ".text",
        ".globl vela_native_enter",
        "vela_native_enter:",
        "   mov sp, x2",
        "   mov x30, x0", // lr = 哨兵（guest 运行到此会 hlt 陷入）
        "   br x1",
    );

    // 哨兵页：R_INTERP 前一页，内容 = svc #0x7ff1（guest 走到这=退出）
    const SENTINEL: u64 = 0x3f00_0000 - 0x1000;
    const SVC_SENTINEL_IMM: u32 = 0x7ff1;

    #[inline]
    fn uc_reg(uctx: *mut u8, i: usize) -> u64 {
        unsafe { (((uctx as usize) + UC_MCONTEXT + MC_REGS + i * 8) as *const u64).read() }
    }
    #[inline]
    fn uc_set(uctx: *mut u8, i: usize, v: u64) {
        unsafe { (((uctx as usize) + UC_MCONTEXT + MC_REGS + i * 8) as *mut u64).write(v) }
    }


    extern "C" fn segv_handler(sig: i32, _info: *mut u8, uctx: *mut u8) {
        unsafe {
            let pc = (((uctx as usize) + UC_MCONTEXT + MC_PC) as *const u64).read();
            let fa = (((uctx as usize) + UC_MCONTEXT) as *const u64).read();
            eprintln!("[native] sig{} pc={:#x} fault={:#x} insn={:#010x}", sig, pc, fa, (pc as *const u32).read_unaligned());
            if let Some(p) = unsafe { PROC.load(Ordering::SeqCst).cast::<vela_kernel::Process>().as_ref() } {
                for a in [0x48ee40u64, 0x48ee48, 0x48ee50, 0x48ee58, 0x48de50, 0x48ee60] {
                    let b = p.mem.read_bytes(a, 8);
                    eprintln!("  M@{:x} = {:#x}", a, u64::from_le_bytes(b.try_into().unwrap()));
                }
            }
            for i in 0..31 {
                let v = (((uctx as usize) + UC_MCONTEXT + MC_REGS + i * 8) as *const u64).read();
                eprintln!("  x{}={:#x}", i, v);
            }
            EXIT.store(-110, Ordering::SeqCst);
            longjmp(JB.load(Ordering::SeqCst), 1);
        }
    }
    extern "C" fn sigill_handler(sig: i32, info: *mut u8, uctx: *mut u8) {
        // native 模式下 guest 的 q0..q31 就是宿主 SIMD 寄存器；
        // 下面的 Rust 代码（syscall 处理/memcpy）会 clobber 它们，必须先保存后恢复。
        tp_enter();
        let mut qbuf = [0u64; 64]; // q0..q31，每对 2xu64
        unsafe {
            core::arch::asm!(
                "stp q0, q1, [{0}], #32",
                "stp q2, q3, [{0}], #32",
                "stp q4, q5, [{0}], #32",
                "stp q6, q7, [{0}], #32",
                "stp q8, q9, [{0}], #32",
                "stp q10, q11, [{0}], #32",
                "stp q12, q13, [{0}], #32",
                "stp q14, q15, [{0}], #32",
                "stp q16, q17, [{0}], #32",
                "stp q18, q19, [{0}], #32",
                "stp q20, q21, [{0}], #32",
                "stp q22, q23, [{0}], #32",
                "stp q24, q25, [{0}], #32",
                "stp q26, q27, [{0}], #32",
                "stp q28, q29, [{0}], #32",
                "stp q30, q31, [{0}], #32",
                inout(reg) qbuf.as_mut_ptr() => _,
                out("v0") _, out("v1") _, out("v2") _, out("v3") _,
                out("v4") _, out("v5") _, out("v6") _, out("v7") _,
            );
        }
        let _ = (sig, info, uctx);
        native_sigill_body(sig, info, uctx);
        tp_leave();
        unsafe {
            core::arch::asm!(
                "ldp q0, q1, [{0}], #32",
                "ldp q2, q3, [{0}], #32",
                "ldp q4, q5, [{0}], #32",
                "ldp q6, q7, [{0}], #32",
                "ldp q8, q9, [{0}], #32",
                "ldp q10, q11, [{0}], #32",
                "ldp q12, q13, [{0}], #32",
                "ldp q14, q15, [{0}], #32",
                "ldp q16, q17, [{0}], #32",
                "ldp q18, q19, [{0}], #32",
                "ldp q20, q21, [{0}], #32",
                "ldp q22, q23, [{0}], #32",
                "ldp q24, q25, [{0}], #32",
                "ldp q26, q27, [{0}], #32",
                "ldp q28, q29, [{0}], #32",
                "ldp q30, q31, [{0}], #32",
                in(reg) qbuf.as_mut_ptr(),
                out("v0") _, out("v1") _, out("v2") _, out("v3") _,
                out("v4") _, out("v5") _, out("v6") _, out("v7") _,
            );
        }
    }

    extern "C" fn native_sigill_body(sig: i32, info: *mut u8, uctx: *mut u8) {
        unsafe { eprintln!("[ILL] pc={:#x} sp={:#x} x0={:#x} x1={:#x} x2={:#x} x8={:#x}", (((uctx as usize) + UC_MCONTEXT + MC_PC) as *const u64).read(), uc_sp(uctx), uc_reg(uctx,0), uc_reg(uctx,1), uc_reg(uctx,2), uc_reg(uctx,8)); }
        eprintln!("[native] SIGILL arg sig={} info={:#x} uctx={:#x}", sig, info as usize, uctx as usize);
        if std::env::var("VELA_NATIVE_MIN").is_ok() {
            unsafe {
                let pcv = (((uctx as usize) + UC_MCONTEXT + MC_PC) as *const u64).read();
                let rv = (((uctx as usize) + UC_MCONTEXT + MC_REGS) as *const u64).read();
                eprintln!("[min] pc={:#x} x0={:#x}", pcv, rv);
                for k in (0..480usize).step_by(8) {
                    let v = (((uctx as usize) + k) as *const u64).read();
                    eprintln!("  uctx+{:3} = {:#018x}", k, v);
                }
                longjmp(JB.load(Ordering::SeqCst), 1)
            };
        }
        unsafe {
            let pc = unsafe { (((uctx as usize) + UC_MCONTEXT + MC_PC) as *const u64).read() };
            let insn = (pc as *const u32).read_unaligned();
            // SVC: 0xD4000000|imm<<5|1；qemu 模式下 svc 已被替换为 HLT: 0xD44FFE20
            let is_svc = (insn & 0xFFE0_001F) == 0xD400_0001;
            let is_hlt = insn == 0xD44F_FE20;
            if !is_svc && !is_hlt {
                eprintln!("[native] 非 svc SIGILL @ {:#x} insn={:#010x} x0={:#x} x1={:#x} x8={:#x}", pc, insn, uc_reg(uctx,0), uc_reg(uctx,1), uc_reg(uctx,8));
                for i in 0..31 { eprintln!("  x{}={:#x}", i, uc_reg(uctx, i)); }
                let sp0 = uc_sp(uctx);
                let pr = PROC.load(Ordering::SeqCst);
                if !pr.is_null() {
                    for k in 0..24u64 {
                        let b = (*pr).mem.read_bytes(sp0 + k * 8, 8);
                        let w = u64::from_le_bytes(b.try_into().unwrap());
                        if w != 0 { eprintln!("  T+{} @{:x} = {:#x}", k, sp0 + k * 8, w); }
                    }
                }
                EXIT.store(-100, Ordering::SeqCst);
                longjmp(JB.load(Ordering::SeqCst), 1);
            }
            let imm = if is_svc { insn >> 5 & 0xffff } else { 0 };
            if imm == SVC_SENTINEL_IMM || (is_hlt && pc == SENTINEL) {
                if std::env::var("VELA_NATIVE_SENTDUMP").is_ok() {
                    for i in 0..31 { eprintln!("  x{}={:#x}", i, uc_reg(uctx, i)); }
                    let sp0 = uc_sp(uctx);
                    let pr = PROC.load(Ordering::SeqCst);
                    if !pr.is_null() {
                        for k in 0..40u64 {
                            let b = (*pr).mem.read_bytes(sp0 + k * 8, 8);
                            let w = u64::from_le_bytes(b.try_into().unwrap());
                            if w != 0 { eprintln!("  T+{} @{:x} = {:#x}", k, sp0 + k * 8, w); }
                        }
                        for a in [0x490230u64, 0x492208, 0x492218, 0x492220, 0x492228, 0x492230] {
                            let b = (*pr).mem.read_bytes(a, 8);
                            let w = u64::from_le_bytes(b.try_into().unwrap());
                            eprintln!("  M@{:#x} = {:#x}", a, w);
                        }
                    }
                }
                longjmp(JB.load(Ordering::SeqCst), 1);
            }
            let p = PROC.load(Ordering::SeqCst);
            // GPR + sp + pc；NZCV/q 由原生执行天然共享，syscall 不需要
            let mut c = vela_cpu::Cpu::new(pc, uc_sp(uctx));
            for i in 0..31 {
                c.x[i] = uc_reg(uctx, i);
            }
            let num = c.x[8];
            let r = (*p).syscall(&mut c);
            c.x[0] = r as u64; // kernel 返回值由调用方写 x0（解释器同样约定）
            for i in 0..31 {
                uc_set(uctx, i, c.x[i]);
            }
            uc_set(uctx, 31, c.sp);
            // pc+=4 由 syscall 语义保持（kernel 不改 pc；信号帧另说）
            (((uctx as usize) + UC_MCONTEXT + MC_PC) as *mut u64).write(pc + 4);
            if num == 93 || num == 94 {
                // kernel 把退出码放 cpu.exit_code（返回值为 0）
                let code = c.exit_code.unwrap_or(r);
                EXIT.store(code, Ordering::SeqCst);
                eprintln!("[exit] num={} code={:#x}", num, code);
                longjmp(JB.load(Ordering::SeqCst), 1);
            }
        }
    }

    #[inline(never)]
    fn uc_sp(uctx: *mut u8) -> u64 {
        unsafe { (((uctx as usize) + UC_MCONTEXT + MC_SP) as *const u64).read() }
    }

    /// 入口：返回 guest 退出码。负数 = 失败/不支持。
    pub fn run_native(mut proc: Box<vela_kernel::Process>) -> i64 {
        unsafe {
            // 1) 四大原生区（guest VA == host VA）
            for &(base, len) in [R_LOW, R_INTERP, R_MEM, R_MMAP, R_STACK].iter() {
                let got = vela_kernel::native_mmap_syscall(base, len);
                if got != base {
                    eprintln!(
                        "[native] mmap {:#x} -> {:#x} 失败（qemu 需 -B 0x100000000 -R 0x8000000000）",
                        base, got
                    );
                    return -102;
                }
                proc.mem.attach_native(base, base, len);
            }
            // 2) 把解释器内存页拍平进原生区
            let pages: Vec<(u64, Vec<u8>)> = proc.mem.dump_pages();
            for (addr, data) in &pages {
                let h = proc
                    .mem
                    .native_xlate(*addr)
                    .unwrap_or_else(|| { eprintln!("[native] 页在区域外: {:#x}, regions={:?}", addr, proc.mem.native); std::process::exit(-103); });
                std::ptr::copy_nonoverlapping(data.as_ptr(), h as *mut u8, data.len());
            }
            // 2.5) qemu-user 会把 guest svc 直通成宿主 syscall 而不发 SIGILL；
            //      验证模式下把所有 svc #0 替换成 HLT（qemu 下触发 SIGILL）
            if std::env::var("VELA_NATIVE_TRAP").is_ok() {
                for (addr, data) in &pages {
                    for k in (0..data.len()).step_by(4) {
                        let w = u32::from_le_bytes(data[k..k+4].try_into().unwrap());
                        if w == 0xD400_0001 {
                            let h = proc.mem.native_xlate(addr + k as u64).unwrap();
                            ((h) as *mut u32).write_unaligned(0xD44F_FE20);
                        }
                    }
                }
            }
            // 3) 装 SIGILL 处理器（svc/HLT 陷入）
            let p: *mut vela_kernel::Process = &mut *proc;
            PROC.store(p, Ordering::SeqCst);
            let sa = SigAction {
                sa_handler: sigill_handler as extern "C" fn(i32, *mut u8, *mut u8) as u64,
                sa_mask: [0; 16],
                sa_flags: 4, // SA_SIGINFO；restorer 由 glibc 自动补
                sa_restorer: 0,
            };
            let sa_segv = SigAction {
                sa_handler: segv_handler as extern "C" fn(i32, *mut u8, *mut u8) as u64,
                sa_mask: [0; 16],
                sa_flags: 4,
                sa_restorer: 0,
            };
            sigaction(11 /* SIGSEGV */, &sa_segv, std::ptr::null_mut());
            sigaction(7 /* SIGBUS */, &sa_segv, std::ptr::null_mut());
            if sigaction(4 /* SIGILL */, &sa, std::ptr::null_mut()) != 0 {
                eprintln!("[native] sigaction 失败");
                return -101;
            }
            // 4) 哨兵页：用 hlt（qemu 下 svc 会被直通成宿主 syscall 而不发 SIGILL）
            (SENTINEL as *mut u32).write(0xD44F_FE20); // hlt #0xFFF

            // 5) setjmp 后跳入 guest（栈由 kernel 建好，在原生区内）
            let mut jb: [u64; 64] = [0; 64];
            JB.store(jb.as_mut_ptr(), Ordering::SeqCst);
            let entry = if std::env::var("VELA_NATIVE_LOOP").is_ok() { SENTINEL } else { proc.entry };
            let gsp = proc.stack_top;
                        eprintln!("[native] entry={:#x} sp={:#x} 哨兵={:#x} 拍平页数={}", entry, gsp, SENTINEL, pages.len());
            eprintln!("[native] entry insn={:#010x} 栈顶={:#018x}", (entry as *const u32).read_unaligned(), (gsp as *const u64).read_unaligned());
            VELA_TP.store(mrs_tpidr(), Ordering::SeqCst); // guest 跑之前记录 vela 自己的 tp
            if setjmp(jb.as_mut_ptr()) == 0 {
                core::arch::asm!(
                    "bl vela_native_enter",
                    in("x0") 0u64, // 必须为 0：crt _start 会把 x0 当 rtld_fini 注册进 atexit！
                    in("x1") entry,
                    in("x2") gsp,
                    options(nostack)
                );
            }
            // longjmp 回到 vela 上下文：tp 可能仍是 guest 的，切回 vela 的再走 libc 清理
            if GUEST_TP.load(Ordering::SeqCst) != 0 { msr_tpidr(VELA_TP.load(Ordering::SeqCst)); }
            EXIT.load(Ordering::SeqCst)
        }
    }
}

#[cfg(target_arch = "aarch64")]
pub use a64::run_native;

#[cfg(not(target_arch = "aarch64"))]
pub fn run_native(_proc: Box<vela_kernel::Process>) -> i64 {
    eprintln!("[native] 原生直调仅支持 arm64 宿主，回退解释器");
    -200
}
