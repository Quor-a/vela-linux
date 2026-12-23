//! ISA 覆盖率扫描器：逐条执行指令，捕获 panic("unimplemented ...")，
//! 输出未实现的指令编码清单。用法：echo 指令hex | isa-scan

use std::io::{BufRead, Write};
use vela_cpu::Cpu;

/// panic 捕获：每条指令独立执行，panic 恢复后继续下一条。
fn try_exec(i: u32) -> Result<(), String> {
    let mut mem = vec![0u8; 1 << 24];
    // 堆栈放在末尾附近，避免越界
    let mut cpu = Cpu::new(0, 0xF00000);
    for (idx, r) in cpu.x.iter_mut().enumerate() {
        *r = 0x1000 + (idx as u64) * 8;
    }
    cpu.sp = 0x80000;
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        cpu.step(i, &mut mem);
    }))
    .map_err(|p| {
        let msg = p
            .downcast_ref::<String>()
            .cloned()
            .or_else(|| p.downcast_ref::<&str>().map(|s| s.to_string()))
            .unwrap_or_else(|| "unknown panic".into());
        msg
    })
}

fn main() {
    let stdin = std::io::stdin();
    let stdout = std::io::stdout();
    let mut out = std::io::BufWriter::new(stdout.lock());
    let mut missing = std::collections::BTreeSet::new();
    for line in stdin.lock().lines() {
        let line = line.unwrap().trim().to_string();
        if line.is_empty() {
            continue;
        }
        let i = match u32::from_str_radix(&line, 16) {
            Ok(v) => v,
            Err(_) => continue,
        };
        // 屏蔽默认 panic 输出
        std::panic::set_hook(Box::new(|_| {}));
        match try_exec(i) {
            Ok(_) => {}
            Err(msg) => {
                if msg.contains("unimplemented") {
                    missing.insert(format!("{} {}", line, msg));
                }
            }
        }
    }
    for m in &missing {
        writeln!(out, "{}", m).unwrap();
    }
    eprintln!("missing total: {}", missing.len());
}
