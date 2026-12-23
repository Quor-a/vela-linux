//! Vela Runtime —— 桌面端 CLI：加载静态 aarch64 ELF 并在用户态内核中运行。

use std::fs;

fn main() {
    let args: Vec<String> = std::env::args().collect();
    if args.len() < 2 {
        eprintln!("usage: vela <static-aarch64-elf> [args...]");
        std::process::exit(2);
    }
    let elf = fs::read(&args[1]).expect("read ELF");
    let guest_argv: Vec<String> = args[1..].to_vec();

    let mut proc = vela_kernel::Process::spawn(&elf, &guest_argv, &[]);
    let mut cpu = vela_cpu::Cpu::new(proc.entry, proc.stack_top);
    // svc -> kernel
    let kernel_ptr = &mut proc as *mut vela_kernel::Process;
    cpu.syscall = Some(Box::new(move |cpu: &mut vela_cpu::Cpu, _num| {
        unsafe { (*kernel_ptr).syscall(cpu) }
    }));
    let code = cpu.run(&mut proc.mem);
    std::process::exit(code.clamp(0, 255) as i32);
}
