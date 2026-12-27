//! Vela CPU — ARM64 (aarch64) 解释器引擎。
//!
//! 逐条解码执行 ARM64 指令；内存访问通过 `GuestMem` trait 委托给
//! 用户态内核（带边界检查）。未实现的指令会 panic 并打印编码，
//! 以便增量补齐（M1 策略）。

pub trait GuestMem {
    fn read(&self, addr: u64, buf: &mut [u8]);
    fn write(&mut self, addr: u64, buf: &[u8]);
    /// 取走未映射/越权访问的故障地址（None=无故障）
    fn take_fault(&mut self) -> Option<u64> { None }
    /// 取指优化：返回页宿主指针（None=走通用 read）
    fn page_ro(&self, _idx: u64) -> Option<*const u8> { None }
}

impl GuestMem for Vec<u8> {
    /// 约定：guest 地址 0..len 直接对应 Vec 下标（kernel 侧负责映射偏移）。
    fn read(&self, addr: u64, buf: &mut [u8]) {
        let a = addr as usize;
        if a + buf.len() > self.len() {
            panic!("guest read OOB: addr={:#x} len={}", addr, buf.len());
        }
        buf.copy_from_slice(&self[a..a + buf.len()]);
    }
    fn write(&mut self, addr: u64, buf: &[u8]) {
        let a = addr as usize;
        if a + buf.len() > self.len() {
            panic!("guest write OOB: addr={:#x} len={}", addr, buf.len());
        }
        self[a..a + buf.len()].copy_from_slice(buf);
    }
}

/// CPU 状态：31 个通用寄存器（x0..x30，x31 语义上由 sp/zr 承担）、
/// SP、PC、NZCV 标志位。
pub static STEP: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
pub static PC: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

pub struct Cpu {
    pub x: [u64; 31],   // x0..x30
    pub sp: u64,
    pub pc: u64,
    pub n: bool,
    pub z: bool,
    pub c: bool,
    pub v: bool,
    /// 宿主传入的 syscall 处理器：svc #0 时回调（返回值写入 x0）。
    pub syscall: Option<Box<dyn FnMut(&mut Cpu, u64) -> i64>>,
    /// 宿主传入的访存故障处理器：SIGSEGV 投递
    pub fault_cb: Option<Box<dyn FnMut(&mut Cpu, u64)>>,
    /// 退出码（kernel 通过 syscall 处理器设置）
    pub exit_code: Option<i64>,
    pub blocked: bool,
    pub was_blocked: bool,
    pub tid: u64, // 0 = 主线程
    /// 线程指针（TPIDR_EL0，用户态模拟）
    pub tpidr: u64,
    /// 最小 SIMD 支持：32 个向量寄存器，各存 [低64位, 高64位]
    pub q: [[u64; 2]; 32],
}

impl Cpu {
    pub fn new(pc: u64, sp: u64) -> Self {
        Cpu {
            x: [0; 31],
            sp,
            pc,
            n: false,
            z: false,
            c: false,
            v: false,
            syscall: None,
            fault_cb: None,
            exit_code: None,
            blocked: false,
            was_blocked: false,
            tid: 0,
            tpidr: 0,
            q: [[0; 2]; 32],
        }
    }

    #[inline]
    fn r(&self, i: u32) -> u64 {
        if i == 31 { 0 } else { self.x[i as usize] }
    }
    #[inline]
    fn r32(&self, i: u32) -> u32 {
        (self.r(i) & 0xFFFF_FFFF) as u32
    }
    #[inline]
    fn w(&mut self, i: u32, v: u64) {
        if i != 31 {
            if std::env::var("VELA_SYSTRACE").is_ok() && i == 6 && v != 0x490150 && self.x[6] == 0x490150 {
                std::eprintln!("[X6-WATCH] x6 was {:#x}, writing {:#x}", self.x[6], v);
            }
            self.x[i as usize] = v;
        }
    }
    #[inline]
    fn w32(&mut self, i: u32, v: u32) {
        if i != 31 {
            self.x[i as usize] = v as u64; // 写 32 位寄存器会清零高 32 位
        }
    }

    /// 执行直到 exit 系 syscall（kernel 设置 exit_code）。
    pub fn run<M: GuestMem>(&mut self, mem: &mut M) -> i64 {
        if std::env::var("VELA_SYSTRACE").is_ok() {
            self.was_blocked = false;
            std::eprintln!("[cpu] run start pc={:#x} x0={:#x} x30={:#x} sp={:#x} blocked={}", self.pc, self.x[0], self.x[30], self.sp, self.blocked);
        }
        let trace = std::env::var("VELA_TRACE").is_ok();
        let debug_now = trace
            || std::env::var("VELA_TRACE_FROM").is_ok()
            || std::env::var("VELA_IMMDBG2").is_ok()
            || std::env::var("VELA_PROBE").is_ok()
            || std::env::var("VELA_PCDUMP").is_ok()
            || std::env::var("VELA_WATCH").is_ok()
            || std::env::var("VELA_MAX_STEPS").is_ok();
        let trace_from: u64 = std::env::var("VELA_TRACE_FROM").ok().and_then(|s| s.parse::<u64>().ok()).unwrap_or(0);
        let immdbg2 = std::env::var("VELA_IMMDBG2").is_ok();
        let probe = std::env::var("VELA_PROBE").is_ok();
        let pcdumps: Vec<u64> = std::env::var("VELA_PCDUMP").ok().map(|s| s.split(',').filter_map(|x| u64::from_str_radix(x.trim_start_matches("0x"), 16).ok()).collect()).unwrap_or_default();
        let max_steps: u64 = std::env::var("VELA_MAX_STEPS").ok().and_then(|s| s.parse().ok()).unwrap_or(u64::MAX);
        let mut steps = 0u64;
        let mut fetch_idx: u64 = u64::MAX;
        let mut fetch_ptr: *const u8 = std::ptr::null();
        let mut fetch_ptr_valid = false;
        let mut watch: Vec<(usize, u64)> = if std::env::var("VELA_WATCH").is_ok() {
            std::env::var("VELA_WATCH").ok()
            .map(|w| w.split(',').filter_map(|x| x.trim().parse::<usize>().ok()).collect::<Vec<usize>>())
            .unwrap_or_default()
            .into_iter().map(|r| (r, self.x[r])).collect()
        } else { Vec::new() };
        loop {
            steps += 1;
            if debug_now {
                STEP.store(steps, std::sync::atomic::Ordering::Relaxed);
                PC.store(self.pc, std::sync::atomic::Ordering::Relaxed);
                if immdbg2 && (self.pc == 0x401cbdd0 || self.pc == 0x401cbde0 || self.pc == 0x401cbde4) {
                    let mut tmp = [0u8; 8]; let mut tp = [0u8; 8];
                    mem.read(self.x[0], &mut tmp);
                    mem.read(self.x[2] + 8, &mut tp);
                    std::eprintln!("[PM] pc={:#x} x0={:#x} x2={:#x} x3={:#x} mem[x0]={:#x} mem[fp]={:#x}", self.pc, self.x[0], self.x[2], self.x[3],
                        u64::from_le_bytes(tmp), u64::from_le_bytes(tp));
                }
                for (r, old) in &watch {
                    let v = self.x[*r];
                    if v != *old {
                        eprintln!("WATCH x{}={:#x} (was {:#x}) at pc={:#x}", r, v, old, self.pc);
                    }
                }
                for (r, old) in watch.iter_mut() { *old = self.x[*r]; }
                if pcdumps.contains(&self.pc) {
                    eprintln!("[PCDUMP pc={:#x}]", self.pc);
                    for k in 0..31 { eprintln!("  x{}={:#x}", k, self.x[k]); }
                }
                if steps > max_steps {
                    panic!("step limit exceeded at pc={:#x} insn={:#010x}", self.pc, {
                        let mut b = [0u8; 4];
                        mem.read(self.pc, &mut b);
                        u32::from_le_bytes(b)
                    });
                }
            }
            // 取指快路径：缓存当前指令页宿主指针（版本号失效）
            let fidx = self.pc / 4096;
            if fidx != fetch_idx {
                match mem.page_ro(fidx) {
                    Some(p) => { fetch_idx = fidx; fetch_ptr = p; fetch_ptr_valid = true; }
                    None => { fetch_ptr_valid = false; fetch_idx = fidx; }
                }
            }
            let i: u32 = if fetch_ptr_valid {
                let off = (self.pc - fidx * 4096) as usize;
                if off <= 4096 - 4 {
                    let mut b = [0u8; 4];
                    b.copy_from_slice(unsafe { std::slice::from_raw_parts(fetch_ptr.add(off), 4) });
                    u32::from_le_bytes(b)
                } else {
                    let mut insn = [0u8; 4];
                    mem.read(self.pc, &mut insn);
                    u32::from_le_bytes(insn)
                }
            } else {
                let mut insn = [0u8; 4];
                mem.read(self.pc, &mut insn);
                u32::from_le_bytes(insn)
            };
            if probe {
                if self.pc == 0x4029b4d0 {
                    let lr = self.x[30];
                    std::eprintln!("[SETSTR] pc={:#x} lr={:#x}", self.pc, lr);
                } else if self.pc == 0x402173b0 {
                    // PyUnicode_AsWideCharString(u)：compact ASCII data 在 obj+0x30
                    let u = self.x[0];
                    let mut hdr = [0u8; 64];
                    mem.read(u, &mut hdr);
                    let len = u64::from_le_bytes(hdr[16..24].try_into().unwrap());
                    let mut data = [0u8; 72];
                    mem.read(u + 0x30, &mut data);
                    let nz = data.iter().position(|&b| b == 0);
                    std::eprintln!("[ACSW] u={:#x} len={} data={:?} nul_at={:?}", u, len, std::str::from_utf8(&data).unwrap_or("?"), nz);
                } else if self.pc == 0x4020d010 {
                    // PyUnicode_FromWideChar(w, -1)：x0 = wide 源
                    let w = self.x[0];
                    let mut buf = [0u8; 256];
                    mem.read(w, &mut buf);
                    let mut s = String::new();
                    let mut zpos = None;
                    for (i, c) in buf.chunks(4).enumerate() {
                        let v = u32::from_le_bytes([c[0],c[1],c[2],c[3]]);
                        if v == 0 { zpos = Some(i); break; }
                        s.push(char::from_u32(v).unwrap_or('?'));
                    }
                    std::eprintln!("[FWC] src={:#x} x1={:#x} len={} zpos={:?} str={}", w, self.x[1], s.chars().count(), zpos, s);
                }
                let pcv = self.pc;
                if pcv >= 0x4020d010 && pcv < 0x4020d630 {
                    if pcv == 0x4020d4f0 || pcv == 0x4020d540 {
                        std::eprintln!("[FWCST] pc={:#x} dst={:#x} q0d0={:#018x}", pcv, self.x[1], self.q[0][0]);
                    }
                    std::eprintln!("[FWCPC] {:#x}", pcv);
                }
            }
            if trace && steps > trace_from {
                eprintln!(
                "	PC={:#x} I={:#010x}	R={:02x?}	f={}{}{}{} q5={:02x?} q4={:02x?} q0={:02x?} q1={:02x?} q3={:02x?} q2={:02x?} q7={:02x?}",
                self.pc, i, self.x,
                self.n as u8,
                self.z as u8,
                self.c as u8,
                self.v as u8,
                &self.q[5], &self.q[4], &self.q[0], &self.q[1], &self.q[3], &self.q[2], &self.q[7]
            );
            }
            let pc0 = self.pc;
            self.step(i, mem);
            if let Some(addr) = mem.take_fault() {
                if let Some(mut cb) = self.fault_cb.take() {
                    cb(self, addr); // 信号框已改写 pc（或终止）
                    self.fault_cb = Some(cb);
                    if let Some(code) = self.exit_code { return code; }
                    continue;
                } else {
                    return 139; // 无处理器：SIGSEGV 默认终止
                }
            }
            if self.blocked {
                // 让出：pc 停在 svc 上，恢复后重试本 syscall
                self.blocked = false;
                self.was_blocked = true;
                return i64::MIN;
            }
            if self.pc == pc0 {
                self.pc = pc0 + 4;
            }
            if let Some(code) = self.exit_code {
                return code;
            }
        }
    }

    pub fn step<M: GuestMem>(&mut self, i: u32, mem: &mut M) -> Option<u64> {
        let pc = self.pc;
        let mut jumped = false;

        // ---- 分支 ----
        if i & 0x7C00_0000 == 0x1400_0000 {
            // B / BL
            let imm = sign_extend26(i & 0x03FF_FFFF) << 2;
            if i & 0x8000_0000 != 0 {
                let lr = pc + 4;
                self.w(30, lr);
            }
            self.pc = (pc as i64 + imm) as u64;
            jumped = true;
        }
        // B.cond
        else if i & 0xFF00_0010 == 0x5400_0000 {
            let imm = sign_extend19((i >> 5) & 0x7_FFFF) << 2;
            let cond = i & 0xF;
            if self.check_cond(cond) {
                self.pc = (pc as i64 + imm) as u64;
                jumped = true;
            }
        }
        // CBZ / CBNZ
        else if i & 0x7E00_0000 == 0x3400_0000 {
            let imm = sign_extend19((i >> 5) & 0x7_FFFF) << 2;
            let rt = i & 0x1F;
            let sf = i >> 31 & 1;
            let v = if sf == 1 { self.r(rt) } else { self.r32(rt) as u64 };
            let taken = if i & 0x0100_0000 != 0 { v != 0 } else { v == 0 };
            if taken {
                self.pc = (pc as i64 + imm) as u64;
                jumped = true;
            }
        }
        // TBZ / TBNZ
        else if i & 0x7E00_0000 == 0x3600_0000 {
            let imm = sign_extend14((i >> 5) & 0x3FFF) << 2;
            let bit = ((i >> 31) as u64) << 5 | ((i >> 19) & 0x1F) as u64;
            let v = self.r(i & 0x1F);
            let taken = if i & 0x0100_0000 != 0 {
                (v >> bit) & 1 == 1
            } else {
                (v >> bit) & 1 == 0
            };
            if taken {
                self.pc = (pc as i64 + imm) as u64;
                jumped = true;
            }
        }
        // ADR / ADRP
        else if i & 0x1F00_0000 == 0x1000_0000 {
            let rd = (i >> 0) & 0x1F;
            let immhi = ((i >> 5) & 0x7_FFFF) as i64;
            let immlo = ((i >> 29) & 0x3) as i64;
            if i & 0x8000_0000 != 0 {
                // ADRP：按 4KB 页计算
                let imm = (immhi << 2 | immlo) << 12;
                let base = sign_extend(imm, 33);
                let v = ((pc & !0xFFF) as i64 + base) as u64;
                self.w(rd, v);
            } else {
                let imm = immhi << 2 | immlo;
                let v = (pc as i64 + sign_extend(imm, 21)) as u64;
                self.w(rd, v);
            }
        }
        // LDR literal (32/64)
        else if i & 0x3F00_0000 == 0x1800_0000 {
            let rt = i & 0x1F;
            let imm = sign_extend19((i >> 5) & 0x7_FFFF) << 2; // imm19 按 4 字节缩放
            let addr = (pc as i64 + imm) as u64;
            let sf = (i >> 30) & 3; // 00:32b 10:64b（01/11 为 simd，未支持）
            if sf == 0 {
                let mut b = [0u8; 4];
                mem.read(addr, &mut b);
                self.w32(rt, u32::from_le_bytes(b));
            } else {
                let mut b = [0u8; 8];
                mem.read(addr, &mut b);
                self.w(rt, u64::from_le_bytes(b));
            }
        }
        // MOV 宽指令 MOVZ/MOVN/MOVK（含 mov 别名）
        else if (i >> 23) & 0x3F == 0b100101 && (i >> 29) & 0x3 != 0b01 {
            let rd = i & 0x1F;
            let hw = (i >> 21) & 0x3;
            let imm16 = (i >> 5) & 0xFFFF;
            let sf = i >> 31 & 1;
            let opc = (i >> 29) & 0x3; // 00 MOVN 10 MOVZ 11 MOVK
            let shift = (hw as u64) * 16;
            if sf == 1 {
                let old = self.r(rd);
                let v = match opc {
                    0b00 => !( (imm16 as u64) << shift ),
                    0b10 => (imm16 as u64) << shift,
                    _ => (old & !(0xFFFF << shift)) | ((imm16 as u64) << shift),
                };
                self.w(rd, v);
            } else {
                let old = self.r32(rd) as u64;
                let v = match opc {
                    0b00 => (!( (imm16 as u64) << shift )) & 0xFFFF_FFFF,
                    0b10 => (imm16 as u64) << shift,
                    _ => (old & !(0xFFFF << shift)) | ((imm16 as u64) << shift),
                };
                self.w32(rd, v as u32);
            }
        }
        // ADD/SUB (immediate)
        else if i & 0x1F00_0000 == 0x1100_0000 {
            let sf = i >> 31 & 1;
            let op = (i >> 30) & 1; // 0 add, 1 sub
            let s = (i >> 29) & 1;
            let sh = (i >> 22) & 1;
            let imm12 = ((i >> 10) & 0xFFF) as u64;
            let imm = if sh == 1 { imm12 << 12 } else { imm12 };
            let rn = (i >> 5) & 0x1F;
            let rd = i & 0x1F;
            let a = self.r_or_sp(rn); // Rn=31 → SP（addsub-imm 特例）
            if sf == 1 {
                let (val, carry, ovf) = if op == 0 {
                    add_with_carry(a, imm, false)
                } else {
                    add_with_carry(a, (!imm) & u64::MAX, true)
                };
                if s == 1 {
                    self.set_flags(val, carry, ovf);
                }
                if rd == 31 && s == 0 { self.set_r_or_sp(31, val) } else { self.w(rd, val) }
            } else {
                let (val, carry, ovf) = if op == 0 {
                    add_with_carry32(a as u32, imm as u32, false)
                } else {
                    add_with_carry32(a as u32, (!(imm as u32)) & u32::MAX, true)
                };
                if s == 1 {
                    let v64 = if (val >> 31) & 1 == 1 { val as u64 | (1u64 << 63) } else { val as u64 & !(1u64 << 63) };
                    self.set_flags(v64, carry, ovf);
                }
                if rd == 31 && s == 0 { self.set_r_or_sp(31, val as u64) } else { self.w32(rd, val as u32) }
            }
        }
        // ADD/SUB (extended register) — bit21=1
        else if i & 0x1F00_0000 == 0x0B00_0000 && i & 0x0020_0000 != 0 {
            let sf = i >> 31 & 1;
            let op = (i >> 30) & 1;
            let s = (i >> 29) & 1;
            let rm = (i >> 16) & 0x1F;
            let option = (i >> 13) & 0x7;
            let imm3 = ((i >> 10) & 0x7) as u32;
            let rn = (i >> 5) & 0x1F;
            let rd = i & 0x1F;
            let a = self.r_or_sp(rn); // Rn=31 → SP
            let rv = self.r(rm);
            // option: 000 UXTB 001 UXTH 010 UXTW 011 UXTX 100 SXTB 101 SXTH 110 SXTW 111 SXTX
            let b = match option {
                0b000 => (rv as u8) as u64,                        // UXTB
                0b001 => (rv as u16) as u64,                       // UXTH
                0b010 => (rv as u32) as u64,                       // UXTW
                0b011 => rv,                                       // UXTX
                0b100 => (rv as u8) as i8 as i64 as u64,           // SXTB
                0b101 => (rv as u16) as i16 as i64 as u64,         // SXTH
                0b110 => (rv as u32) as i32 as i64 as u64,          // SXTW
                0b111 => (rv as i64) as u64,                       // SXTX
                _ => rv,
            } << imm3;
            let m = mask(sf == 1);
            let (val, carry, ovf) = if op == 0 {
                if sf == 1 {
                    add_with_carry(a, b & m, false)
                } else {
                    let (v, c, o) = add_with_carry32(a as u32, (b & m) as u32, false);
                    (v as u64, c, o)
                }
            } else {
                if sf == 1 {
                    add_with_carry(a, (!b) & u64::MAX & m, true)
                } else {
                    let (v, c, o) = add_with_carry32(a as u32, (!b & m) as u32, true);
                    (v as u64, c, o)
                }
            };
            if s == 1 {
                // 32 位时 N 必须取 bit31：符号扩展后再设标志
                let fv = if sf == 1 { val } else { (val as u32) as i32 as i64 as u64 };
                self.set_flags(fv, carry, ovf);
            }
            if rd == 31 && s == 0 {
                self.set_r_or_sp(31, val & m);
            } else if sf == 1 {
                self.w(rd, val & m)
            } else {
                self.w32(rd, val as u32)
            }
        }
        // ADD/SUB (shifted register)
        else if i & 0x1F00_0000 == 0x0B00_0000 {
            let sf = i >> 31 & 1;
            let op = (i >> 30) & 1;
            let s = (i >> 29) & 1;
            let rm = (i >> 16) & 0x1F;
            let imm6 = ((i >> 10) & 0x3F) as u32;
            let rn = (i >> 5) & 0x1F;
            let rd = i & 0x1F;
            let shift_type = (i >> 22) & 0x3;
            let a = if sf == 1 { self.r(rn) } else { self.r32(rn) as u64 };
            let b = if sf == 1 { self.r(rm) } else { self.r32(rm) as u64 };
            let b = shift_val(b, shift_type, imm6, sf == 1);
            if sf == 1 {
                let (val, carry, ovf) = if op == 0 {
                    add_with_carry(a, b, false)
                } else {
                    add_with_carry(a, (!b) & u64::MAX, true)
                };
                if s == 1 {
                    self.set_flags(val, carry, ovf);
                }
                self.w(rd, val);
            } else {
                let (val, carry, ovf) = if op == 0 {
                    add_with_carry32(a as u32, b as u32, false)
                } else {
                    add_with_carry32(a as u32, (!(b as u32)) & u32::MAX, true)
                };
                if s == 1 {
                    // 32 位时 N 必须取 bit31：符号扩展后再设标志
                    self.set_flags((val as u32) as i32 as i64 as u64, carry, ovf);
                }
                self.w32(rd, val as u32);
            }
        }
        // ADC/ADCS/SBC/SBCS（带进位加减）：sf op S 11010 00000 Rm Rn Rd
        else if i & 0x1FE0_0000 == 0x1A00_0000 {
            let sf = i >> 31 & 1;
            let op = (i >> 30) & 1;
            let s = (i >> 29) & 1;
            let rm = (i >> 16) & 0x1F;
            let rn = (i >> 5) & 0x1F;
            let rd = i & 0x1F;
            let cin = self.c;
            let a = if sf == 1 { self.r(rn) } else { self.r32(rn) as u64 };
            let b = if sf == 1 { self.r(rm) } else { self.r32(rm) as u64 };
            if sf == 1 {
                let (val, carry, ovf) = if op == 0 {
                    add_with_carry(a, b, cin)
                } else {
                    add_with_carry(a, (!b) & u64::MAX, !cin)
                };
                if s == 1 { self.set_flags(val, carry, ovf); }
                self.w(rd, val);
            } else {
                let (val, carry, ovf) = if op == 0 {
                    add_with_carry32(a as u32, b as u32, cin)
                } else {
                    add_with_carry32(a as u32, (!(b as u32)) & u32::MAX, !cin)
                };
                if s == 1 { self.set_flags((val as u32) as i32 as i64 as u64, carry, ovf); }
                self.w32(rd, val as u32);
            }
        }
        // 逻辑立即数（AND/ORR/EOR/ANDS）
        else if i & 0x1F00_0000 == 0x1200_0000 {
            let sf = i >> 31 & 1;
            let opc = (i >> 29) & 0x3;
            let rn = (i >> 5) & 0x1F;
            let rd = i & 0x1F;
            let immr = (i >> 16) & 0x3F;
            let imms = (i >> 10) & 0x3F;
            let n = (i >> 22) & 1;
            let imm = decode_bitmask(n, immr, imms, sf == 1);
            let a = if sf == 1 { self.r(rn) } else { self.r32(rn) as u64 };
            let val = match opc & 0b11 {
                0b00 => a & imm,  // AND
                0b01 => a | imm,  // ORR
                0b10 => a ^ imm,  // EOR
                _ => a & imm,     // ANDS（bit0=1 且置标志）
            };
            if sf == 1 {
                if opc == 0b11 {
                    self.n = val >> 63 == 1;
                    self.z = val == 0;
                    self.c = false;
                    self.v = false;
                }
                self.w(rd, val);
            } else {
                if opc == 0b11 {
                    self.n = (val as u32) >> 31 == 1;
                    self.z = val == 0;
                    self.c = false;
                    self.v = false;
                }
                self.w32(rd, val as u32);
            }
        }
        // 逻辑移位寄存器（AND/ORR/EOR/BIC/ORN/EON/ANDS/TST）
        else if i & 0x1F00_0000 == 0x0A00_0000 {
            let sf = i >> 31 & 1;
            let opc = (i >> 29) & 0x3;
            let rm = (i >> 16) & 0x1F;
            let imm6 = ((i >> 10) & 0x3F) as u32;
            let rn = (i >> 5) & 0x1F;
            let rd = i & 0x1F;
            let shift_type = (i >> 22) & 0x3;
            let nbit = (i >> 21) & 1;
            let a = if sf == 1 { self.r(rn) } else { self.r32(rn) as u64 };
            let mut b = if sf == 1 { self.r(rm) } else { self.r32(rm) as u64 };
            b = shift_val(b, shift_type, imm6, sf == 1);
            if nbit == 1 {
                b = (!b) & mask(sf == 1);
            }
            let val = match opc & 3 {
                0b00 | 0b11 => a & b, // AND / ANDS
                0b01 => a | b,        // ORR / ORN(nbit 处理过)
                _ => a ^ b,           // EOR / EON
            };
            let v = val & mask(sf == 1);
            if sf == 1 {
                if opc == 0b11 {
                    self.n = v >> 63 == 1;
                    self.z = v == 0;
                    self.c = false;
                    self.v = false;
                }
                self.w(rd, v);
            } else {
                if opc == 0b11 {
                    self.n = (v as u32) >> 31 == 1;
                    self.z = v == 0;
                    self.c = false;
                    self.v = false;
                }
                self.w32(rd, v as u32);
            }
        }
        // 位段/移位：SBFM/BFM/UBFM（含 lsl/lsr/asr/sxtw/ubfx…）
        else if i & 0x1F80_0000 == 0x1300_0000 {
            let sf = i >> 31 & 1;
            let opc = (i >> 29) & 0x3;
            let immr = ((i >> 16) & 0x3F) as u32 as i64;
            let imms = ((i >> 10) & 0x3F) as u32 as i64;
            let rn = (i >> 5) & 0x1F;
            let rd = i & 0x1F;
            let size: i64 = if sf == 1 { 64 } else { 32 };
            let src = if sf == 1 { self.r(rn) } else { self.r32(rn) as u64 };
            let dmask: u64 = if sf == 1 { u64::MAX } else { 0xFFFF_FFFF };
            let mask = |w: i64| -> u64 { if w >= 64 { u64::MAX } else { (1u64 << w) - 1 } };
            let v = match opc {
                0b00 => {
                    // SBFM
                    if imms >= immr {
                        let width = imms - immr + 1;
                        let field = (src >> immr) & mask(width);
                        if (src >> imms) & 1 == 1 { field | (!mask(width) & dmask) } else { field }
                    } else {
                        // wrap（含 sbfiz/LSL）：dst = Extend(src[imms:0], 符号/零) << (size - immr)
                        let low = src & mask(imms + 1);
                        let ext = if opc == 0b00 && (src >> imms) & 1 == 1 {
                            low | (!mask(imms + 1) & dmask)
                        } else {
                            low
                        };
                        (ext << (size - immr)) & dmask
                    }
                }
                0b10 => {
                    // UBFM
                    if imms >= immr {
                        (src >> immr) & mask(imms - immr + 1)
                    } else {
                        // wrap：dst = ZeroExtend(src[imms:0]) << (size - immr)
                        (src & mask(imms + 1)) << (size - immr) & dmask
                    }
                }
                _ => {
                    // BFM（按 qemu 对拍校准）：imms>=immr → dst[imms-immr:0]=src[imms:immr]；
                    // wrap → dst = (dst & ~ROR(ones(imms+1),immr)) | (ROR(src,immr) & ROR(...))
                    let srcv = src & dmask; // w 寄存器源值需先截断到 32 位
                    let dstv = if sf == 1 { self.r(rd) } else { self.r32(rd) as u64 };
                    if std::env::var("VELA_BFMDBG").is_ok() {
                        eprintln!("[bfm] pc={:#x} i={:#010x} sf={} immr={} imms={} src={:#x} dst={:#x}", self.pc, i, sf, immr, imms, src, dstv);
                    }
                    if imms >= immr {
                        let w = (imms - immr + 1) as i64;
                        (dstv & !mask(w) & dmask) | ((srcv >> immr) & mask(w))
                    } else {
                        let wm = if immr == 0 { mask(imms + 1) } else {
                            ((mask(imms + 1) >> immr) | (mask(imms + 1) << (size - immr))) & dmask
                        };
                        let val = if immr == 0 { srcv } else {
                            ((srcv >> immr) | (srcv << (size - immr))) & dmask
                        };
                        (dstv & !wm & dmask) | (val & wm)
                    }
                }
            };
            if sf == 1 {
                self.w(rd, v);
            } else {
                self.w32(rd, v as u32);
            }
        }
        // EXTR (ROR imm)：sf=1 时 N=1；结果 = (Xn:Xm) >> lsb 的低 size 位
        else if i & 0x7FC0_0000 == 0x13C0_0000 || i & 0x7FC0_0000 == 0x1380_0000 {
            let sf = i >> 31 & 1;
            let immr = ((i >> 10) & 0x3F) as u32; // EXTR：immr/imms 都在 bits15-10（= lsb）
            let rm = (i >> 16) & 0x1F;
            let rn = (i >> 5) & 0x1F;
            let rd = i & 0x1F;
            let v = if sf == 1 {
                let val = ((self.r(rn) as u128) << 64) | self.r(rm) as u128;
                (val >> immr) as u64
            } else {
                let val = ((self.r32(rn) as u64) << 32) | self.r32(rm) as u64;
                ((val >> immr) & 0xFFFF_FFFF) as u32 as u64
            };
            if sf == 1 { self.w(rd, v) } else { self.w32(rd, v as u32) }
        }
        // CSEL/CSINC/CSINV/CSNEG
        else if i & 0x7FE0_0800 == 0x1A80_0000 || i & 0x7FE0_0800 == 0x5A80_0000 {
            let sf = i >> 31 & 1;
            // op 编码：bit30<<1 | bit10（实测：csel=0x9A821020, csinc=0x9A821420,
            // csinv=0xDA821020, csneg=0xDA821420）；不能读 bits11-10
            let op = ((i >> 30) & 1) << 1 | ((i >> 10) & 1); // 00 CSEL 01 CSINC 10 CSINV 11 CSNEG
            let rm = (i >> 16) & 0x1F;
            let cond = (i >> 12) & 0xF;
            let rn = (i >> 5) & 0x1F;
            let rd = i & 0x1F;
            let cond_true = self.check_cond(cond);
            let chosen = if cond_true { rn } else { rm };
            let a = if sf == 1 { self.r(chosen) } else { self.r32(chosen) as u64 };
            let v = match op {
                0b00 => a,
                // CSINC/CSINV/CSNEG 只在条件不成立（选 Rm）时对值做变换；
                // 条件成立时必须原样返回 Rn（之前无条件取反导致 CSINV 选 Rn 时也取反）
                0b01 => if cond_true { a } else { a.wrapping_add(1) },
                0b10 => if cond_true { a } else { !a },
                _ => if cond_true { a } else { (0u64).wrapping_sub(a) },
            } & mask(sf == 1);
            if sf == 1 { self.w(rd, v) } else { self.w32(rd, v as u32) }
        }
        // CCMP/CCMN (imm 或 reg)
        else if i & 0x7FE0_0C00 == 0x3A40_0800 || i & 0x7FE0_0C00 == 0x3A40_0000
             || i & 0x7FE0_0C00 == 0x7A40_0800 || i & 0x7FE0_0C00 == 0x7A40_0000 {
            let sf = i >> 31 & 1;
            let op = (i >> 30) & 1; // 0 CCMP 1 CCMN
            let cond = (i >> 12) & 0xF;
            let rn = (i >> 5) & 0x1F;
            let is_imm = (i >> 10) & 0x3 == 0b10; // bits11-10: imm 形式=10，寄存器形式=00
            let a = if sf == 1 { self.r(rn) } else { self.r32(rn) as u64 };
            let b = if is_imm {
                ((i >> 16) & 0x1F) as u64
            } else {
                if sf == 1 { self.r((i >> 16) & 0x1F) } else { self.r32((i >> 16) & 0x1F) as u64 }
            };
            if std::env::var("VELA_SYSTRACE").is_ok() && i == 0xfa460000 {
                std::eprintln!("[CCMP] pc={:#x} a={:#x} b={:#x} x6={:#x} rm={}", pc, a, b, self.x[6], (i >> 16) & 0x1F);
            }
            if std::env::var("VELA_CCMPDBG").is_ok() {
                std::eprintln!("[CDBG] pc={:#x} insn={:#x} cond={} taken={} a={} b={} op={} is_imm={}", pc, i, cond, self.check_cond(cond), a, b, op, is_imm);
            }
            if self.check_cond(cond) {
                // op bit30: 1 = CCMP（比较=a-b），0 = CCMN（a+b）
                // sf=0（W 寄存器）：必须按 32 位宽度运算，进位/溢出从 bit32 取
                let (val, carry, ovf) = if op == 1 {
                    if sf == 1 {
                        add_with_carry(a, (!b) & mask(true), true)
                    } else {
                        let (v, c, o) = add_with_carry32(a as u32, !(b as u32), true);
                        (v as u64, c, o)
                    }
                } else {
                    if sf == 1 {
                        add_with_carry(a, b, false)
                    } else {
                        let (v, c, o) = add_with_carry32(a as u32, b as u32, false);
                        (v as u64, c, o)
                    }
                };
                // CCMP sf=0 时 N 取 bit31
                let fv = if sf == 1 { val } else { (val as u32) as i32 as i64 as u64 };
                self.set_flags(fv, carry, ovf);
                if std::env::var("VELA_CCMPDBG").is_ok() {
                    std::eprintln!("[CDBG3] pc={:#x} after set_flags z={} c={}", pc, self.z, self.c);
                }
                if std::env::var("VELA_SYSTRACE").is_ok() && pc == 0x404178 {
                    std::eprintln!("[CCMPFLAGS] val={:#x} z={} c={}", val, self.z, self.c);
                }
            } else {
                let nzcv = ((i >> 0) & 0xF) as u32;
                self.n = nzcv & 8 != 0;
                self.z = nzcv & 4 != 0;
                self.c = nzcv & 2 != 0;
                self.v = nzcv & 1 != 0;
            }
        }
        // UDIV/SDIV
        // LSLV/LSRV/ASRV/RORV（可变移位）
        else if i & 0x7F00_F000 == 0x1A00_2000 {
            let sf = i >> 31 & 1;
            let rm = (i >> 16) & 0x1F;
            let rn = (i >> 5) & 0x1F;
            let rd = i & 0x1F;
            let op = (i >> 10) & 0x3;
            let a = if sf == 1 { self.r(rn) } else { self.r32(rn) as u64 };
            let b = if sf == 1 { self.r(rm) } else { self.r32(rm) as u64 };
            let size = if sf == 1 { 64 } else { 32 };
            let amt = if sf == 1 { (b % (size as u64)) as u32 } else { (b % (size as u64)) as u32 };
            if std::env::var("VELA_SYSTRACE").is_ok() && i == 0x1ac520c7 {
                std::eprintln!("LSLV insn={:#x} rn={} rm={} a={:#x} b={:#x} amt={} op={}", i, rn, rm, a, b, amt, op);
            }
            let v = match op {
                0b00 => shift_val(a, 0, amt, sf == 1),   // LSLV
                0b01 => shift_val(a, 1, amt, sf == 1),   // LSRV
                0b10 => shift_val(a, 2, amt, sf == 1),   // ASRV
                _ => rotate_right(a, amt, size),          // RORV
            };
            if sf == 1 { self.w(rd, v) } else { self.w32(rd, v as u32) }
        }
        // 3 源乘法族：MADD/MSUB（32/64 位）、SMADDL/SMSUBL、UMADDL/UMSUBL、SMULH/UMULH
        // 编码：sf 00 11011 op31[23:21] Rm o0[15] Ra Rn Rd
        // op31: 000=MADD/MSUB(64/32 按 sf)，001=SMADDL/SMSUBL，010=SMULH，101=UMADDL/UMSUBL，110=UMULH
        else if i & 0x1F00_0000 == 0x1B00_0000 && matches!((i >> 21) & 7, 0 | 1 | 2 | 5 | 6) {
            let op31 = (i >> 21) & 7;
            let msub = (i >> 15) & 1 == 1;
            let rm = (i >> 16) & 0x1F;
            let ra = (i >> 10) & 0x1F;
            let rn = (i >> 5) & 0x1F;
            let rd = i & 0x1F;
            let sf = i >> 31 & 1;
            if op31 == 2 {
                // SMULH：128 位符号乘取高半
                let a = self.r(rn) as i64 as i128;
                let b = self.r(rm) as i64 as i128;
                self.w(rd, ((a * b) >> 64) as u64);
            } else if op31 == 6 {
                // UMULH
                let p = (self.r(rn) as u128) * (self.r(rm) as u128);
                self.w(rd, (p >> 64) as u64);
            } else {
                let (a, b) = match op31 {
                    0b000 => {
                        if sf == 1 { (self.r(rn), self.r(rm)) }
                        else { (self.r32(rn) as u64, self.r32(rm) as u64) }
                    }
                    0b001 => (self.r32(rn) as i32 as i64 as u64, self.r32(rm) as i32 as i64 as u64), // SMADDL/SMSUBL
                    _ => (self.r32(rn) as u64, self.r32(rm) as u64), // UMADDL/UMSUBL
                };
                let (a, b) = (a as i128, b as i128);
                let acc = self.r(ra) as i128;
                let v = if msub { acc - a * b } else { acc + a * b };
                if op31 == 0 && sf == 0 { self.w32(rd, v as u32); }
                else { self.w(rd, v as u64); }
            }
        }
        else if i & 0x7FE0_FC00 == 0x1AC0_0800 || i & 0x7FE0_FC00 == 0x1AC0_0C00 {
            let sf = i >> 31 & 1;
            let sgn = i & 0x0000_0400 != 0; // bit10: 1=SDIV 0=UDIV
            let rm = (i >> 16) & 0x1F;
            let rn = (i >> 5) & 0x1F;
            let rd = i & 0x1F;
            if sf == 1 {
                let a = self.r(rn) as i64;
                let b = self.r(rm) as i64;
                let v = if sgn {
                    if b == 0 { 0 } else if a == i64::MIN && b == -1 { a } else { a / b }
                } else {
                    if b == 0 { 0 } else { (a as u64 / b as u64) as i64 }
                };
                self.w(rd, v as u64);
            } else {
                let a = self.r32(rn);
                let b = self.r32(rm);
                let v: u32 = if sgn {
                    if b == 0 { 0 } else { (a as i32).wrapping_div(b as i32) as u32 }
                } else {
                    if b == 0 { 0 } else { a / b }
                };
                self.w32(rd, v);
            }
        }
        // MADD/MSUB（含 MUL/MNEG）
        else if i & 0x7FE0_0000 == 0x1B00_0000 {
            let sf = i >> 31 & 1;
            let op = (i >> 21) & 1; // 0 MADD 1 MSUB
            let rm = (i >> 16) & 0x1F;
            let ra = (i >> 10) & 0x1F;
            let rn = (i >> 5) & 0x1F;
            let rd = i & 0x1F;
            if sf == 1 {
                let a = self.r(rn) as i64;
                let b = self.r(rm) as i64;
                let c = self.r(ra) as i64;
                let v = if op == 0 { c.wrapping_add(a.wrapping_mul(b)) } else { c.wrapping_sub(a.wrapping_mul(b)) };
                self.w(rd, v as u64);
            } else {
                let a = self.r32(rn) as i32;
                let b = self.r32(rm) as i32;
                let c = self.r32(ra) as i32;
                let v = if op == 0 { c.wrapping_add(a.wrapping_mul(b)) } else { c.wrapping_sub(a.wrapping_mul(b)) };
                self.w32(rd, v as u32);
            }
        }
        // BR / BLR / RET
        else if i & 0xFE1F_FC00 == 0xD61F_0000 {
            let op = (i >> 21) & 0x3;
            let rn = (i >> 5) & 0x1F;
            let target = self.r(rn);
            match op {
                0b00 => {
                    self.pc = target;
                    jumped = true;
                } // BR
                0b01 => {
                    self.w(30, pc + 4);
                    self.pc = target;
                    jumped = true;
                } // BLR
                _ => {
                    self.pc = target;
                    jumped = true;
                } // RET
            }
        }
        // DC ZVA：清 Rt 所在 64 字节对齐块（glibc memset 依赖）
        else if i & 0xFFFF_FFE0 == 0xD50B_7420 {
            let addr = self.r((i >> 0) & 0x1F) & !0x3F;
            let z = [0u8; 64];
            mem.write(addr, &z);
        }
        // MRS
        else if i & 0xFFF0_0000 == 0xD530_0000 {
            let rd = (i >> 0) & 0x1F;
            let sysreg = (i >> 5) & 0x7FFF;
            // TPIDR_EL0 (0x5E83) / TPIDRRO_EL0 (0x5E82)：线程指针
            let v = if sysreg == 0x5E83 || sysreg == 0x5E82 { self.tpidr } else if sysreg == 0x5807 { 4 } else { 0 }; // DCZID_EL0 = 0xd53b00e5 的 sysreg 字段 0x5807

            self.w(rd, v);
        }
        // MSR（寄存器变体）
        else if i & 0xFFF0_0000 == 0xD510_0000 {
            let sysreg = (i >> 5) & 0x7FFF;
            if sysreg == 0x5E82 || sysreg == 0x5E83 {
                self.tpidr = self.r((i >> 0) & 0x1F);
            }
            // 其余系统寄存器写入忽略
        }
        // MSR（立即数变体）
        else if i & 0xFFF0_0000 == 0xD500_0000 {
            // 忽略
        }
        // SVC
        else if i & 0xFFE0_001F == 0xD400_0001 {
            let num = self.x[8]; // x8 为 syscall 号
            let mut f = self.syscall.take();
            let pc0 = self.pc;
            let ret = match &mut f {
                Some(g) => g(self, num),
                None => panic!("no syscall handler"),
            };
            self.syscall = f;
            // 内核若已改 pc（信号投递/rt_sigreturn），x0 已由内核设置，勿覆盖
            // blocked（EAGAIN 让出）时不写返回值，保留寄存器现场供重试
            if self.pc == pc0 && !self.blocked {
                self.w(0, ret as u64);
            }
        }
        // ---- Load/Store 家族 ----
        // PAIR: STP/LDP (bits30-25 = 101000? 用 (i & 0x7C00_0000) == 0x2800_0000 判定)
        // PAIR: STP/LDP/LDPSW（bits29-27 = 101, bit25 = 0）
        else if (i >> 27) & 0x7 == 0b101 && (i >> 25) & 1 == 0 {
            let sf = (i >> 31) & 1;
            let rt = i & 0x1F;
            let rn = (i >> 5) & 0x1F;
            let rt2 = (i >> 10) & 0x1F;
            let mode = (i >> 23) & 0x3; // 01 post, 10 pre? 按 ARM: bits23-22? 此处用 imm 后两位
            let imm7 = ((i >> 15) & 0x7F) as i64;
            let opc_pair = (i >> 30) & 0x3;
            let v_field = (i >> 26) & 1; // V=1 → 128 位 Q pair
            let is_vec = v_field == 1;
            let scale = if is_vec { match opc_pair { 0b10 => 4, 0b01 => 3, _ => 2 } } else { match opc_pair { 0b10 | 0b11 => 3, _ => 2 } };
            let bytes = 1usize << scale;
            let disp = sign_extend(imm7, 7) << scale;
            // 寻址模式在 bits 25-23：010 = signed offset, 011 = pre, 001 = post, 000 = LDNP/STNP
            let am_hi = (i >> 23) & 0x7;
            let mut addr = self.r_or_sp(rn);
            if am_hi != 0b001 {
                // signed-offset / pre-index / non-temporal 都要加偏移；仅 post 用原址
                addr = (addr as i64 + disp) as u64;
            }
            let is_load = i & 0x0040_0000 != 0;
            if is_load {
                if is_vec {
                    let b = mem_read(mem, addr, 16);
                    self.q[rt as usize][0] = u64::from_le_bytes(b[0..8].try_into().unwrap());
                    self.q[rt as usize][1] = u64::from_le_bytes(b[8..16].try_into().unwrap());
                    let b2 = mem_read(mem, addr + 16, 16);
                    self.q[rt2 as usize][0] = u64::from_le_bytes(b2[0..8].try_into().unwrap());
                    self.q[rt2 as usize][1] = u64::from_le_bytes(b2[8..16].try_into().unwrap());
                } else {
                    let b1 = mem_read(mem, addr, bytes);
                    let b2 = mem_read(mem, addr + bytes as u64, bytes);
                    let v1 = read_int(&b1);
                    let v2 = read_int(&b2);
                    if opc_pair == 0b01 {
                        // LDPSW：符号扩展
                        self.w(rt, (v1 as u32) as i32 as i64 as u64);
                        self.w(rt2, (v2 as u32) as i32 as i64 as u64);
                    } else if bytes == 8 {
                        self.w(rt, v1);
                        self.w(rt2, v2);
                    } else {
                        self.w32(rt, v1 as u32);
                        self.w32(rt2, v2 as u32);
                    }
                }
            } else {
                if is_vec {
                    let mut b1 = self.q[rt as usize][0].to_le_bytes().to_vec();
                    b1.extend(self.q[rt as usize][1].to_le_bytes());
                    b1.truncate(bytes);
                    let mut b2 = self.q[rt2 as usize][0].to_le_bytes().to_vec();
                    b2.extend(self.q[rt2 as usize][1].to_le_bytes());
                    b2.truncate(bytes);
                    mem.write(addr, &b1);
                    if std::env::var("VELA_WMEM").is_ok() { std::eprintln!("[XW] pc={:#x} addr={:#x}", pc, if false {0} else {addr}); }
                    mem.write(addr + bytes as u64, &b2);
                    if std::env::var("VELA_WMEM").is_ok() { std::eprintln!("[XW] pc={:#x} addr={:#x}", pc, if false {0} else {addr}); }
                } else {
                    let v1 = if sf == 1 { self.r(rt) } else { self.r32(rt) as u64 };
                    let v2 = if sf == 1 { self.r(rt2) } else { self.r32(rt2) as u64 };
                    let b1 = if bytes == 8 { v1.to_le_bytes().to_vec() } else { (v1 as u32).to_le_bytes().to_vec() };
                    let b2 = if bytes == 8 { v2.to_le_bytes().to_vec() } else { (v2 as u32).to_le_bytes().to_vec() };
                    if std::env::var("VELA_SYSTRACE").is_ok() && i == 0x29015e7f {
                        std::eprintln!("[STP] addr={:#x} v1={:#x} v2={:#x} bytes={}", addr, v1, v2, bytes);
                    }
                    mem.write(addr, &b1);
                    if std::env::var("VELA_WMEM").is_ok() { std::eprintln!("[XW] pc={:#x} addr={:#x}", pc, if false {0} else {addr}); }
                    mem.write(addr + bytes as u64, &b2);
                    if std::env::var("VELA_WMEM").is_ok() { std::eprintln!("[XW] pc={:#x} addr={:#x}", pc, if false {0} else {addr}); }
                }
            }
            if am_hi == 0b001 {
                let a = self.r_or_sp(rn); // post
                self.set_r_or_sp(rn, (a as i64 + disp) as u64);
            } else if am_hi == 0b011 {
                self.set_r_or_sp(rn, addr); // pre 回写
            }
        }
        // SINGLE: LDR/STR 全家族 (bits29-26 = 1110, bits25-24 != 10 排除 CCMP/CCMN)
        else if (i >> 26) & 0xF == 0xE && (i >> 24) & 0x3 != 0b10
            && !((i >> 24) & 0x3F == 0x38 && (i >> 21) & 1 == 1 && (i >> 11) & 1 == 0) {
            let size = (i >> 30) & 0x3;
            let opc = (i >> 22) & 0x3;
            let rn = (i >> 5) & 0x1F;
            let rt = i & 0x1F;
            let is_load = ((i >> 22) & 0x3) != 0b00; // opc: 01=LDR/LDRB… 10=LDRSW/PRFM；00=STR 家族
            let sub = (i >> 24) & 0x3; // 01 = unsigned offset; 00 = imm9 家族
            if std::env::var("VELA_SYSTRACE").is_ok() && pc == 0x404168 {
                std::eprintln!("[LDRPI] insn={:#x} size={} sub={} rt={} addr_rn={:#x}", i, size, sub, rt, self.r_or_sp(rn));
            }
            let (addr, wb) = if sub == 0b01 {
                // unsigned offset: imm12 << size（bit21 属于 imm12，不是寄存器偏移标志）
                let disp = (((i >> 10) & 0xFFF) as i64) << size;
                ((self.r_or_sp(rn) as i64 + disp) as u64, false)
            } else if sub == 0b01 {
                // 寄存器偏移（bits25-24=01, bit21=1）
                let rm = (i >> 16) & 0x1F;
                let shift = (i >> 12) & 1;
                let ext = (i >> 13) & 0x3;
                let mut b = self.r(rm);
                if ext & 1 == 1 { b = (b as u32) as u64; }
                if shift == 1 { b <<= size; }
                ((self.r_or_sp(rn) as i64).wrapping_add(b as i64) as u64, false)
            } else {
                let mode = (i >> 10) & 0x3; // 00 unscaled, 01 post, 11 pre, 10 reg-offset
                match mode {
                    0b10 => {
                        // 寄存器偏移。option = bits15-13：000 UXTB 001 UXTH 010 UXTW 011 UXTX
                        // 100 SXTB 101 SXTH 110 SXTW 111 SXTX；UXTX/SXTX 不得截断到 32 位
                        let rm = (i >> 16) & 0x1F;
                        let shift = (i >> 12) & 1;
                        let opt = (i >> 13) & 0x7;
                        let raw = self.r(rm);
                        let mut b = match opt {
                            0b010 => (raw as u32) as u64,
                            0b110 => ((raw as u32) as i32) as i64 as u64,
                            0b001 => ((raw as u16) as i16) as i64 as u64,
                            0b101 => ((raw as u8) as i8) as i64 as u64,
                            _ => raw,
                        };
                        if shift == 1 { b <<= size; }
                        let addr = (self.r_or_sp(rn) as i64).wrapping_add(b as i64) as u64;
                        (addr, false)
                    }
                    0b00 => {
                        // unscaled imm9
                        let disp = sign_extend(((i >> 12) & 0x1FF) as i64, 9);
                        ((self.r_or_sp(rn) as i64 + disp) as u64, false)
                    }
                    0b01 => {
                        // post-index: 用原基址
                        (self.r_or_sp(rn), false)
                    }
                    _ => {
                        // pre-index
                        let disp = sign_extend(((i >> 12) & 0x1FF) as i64, 9);
                        let a = (self.r_or_sp(rn) as i64 + disp) as u64;
                        (a, true)
                    }
                }
            };
            if opc == 2 && size == 3 {
                // PRFM：忽略
            } else if is_load {
                let bytes = 1usize << size;
                let b = mem_read(mem, addr, bytes);
                let v = read_int(&b);
                match (size, opc) {
                    // 无符号偏移/寄存器偏移/imm9 家族统一 (size,opc) 表：
                    // opc bit0 = L；奇数才是 load。(0,1)=LDRB 零扩展！(0,2)/(0,3)=LDRSB 符号扩展
                    (0, 1) => self.w(rt, v & 0xFF), // LDRB（零扩展）
                    (1, 1) => self.w(rt, v & 0xFFFF), // LDRH（零扩展）
                    (0, 2) | (0, 3) => self.w(rt, (v as u8) as i8 as i64 as u64), // LDRSB
                    (1, 2) | (1, 3) => self.w(rt, (v as u16) as i16 as i64 as u64), // LDRSH
                    (2, 1) => self.w32(rt, v as u32), // LDR w
                    (3, 1) => {
                        if std::env::var("VELA_SYSTRACE").is_ok() && pc == 0x404168 {
                            std::eprintln!("[LDRX] v={:#x} -> x{}", v, rt);
                        }
                        self.w(rt, v);
                        if std::env::var("VELA_SYSTRACE").is_ok() && pc == 0x404168 {
                            std::eprintln!("[LDRX] after w: x6={:#x} x[6]={:#x}", self.r(6), self.x[6]);
                        }
                    } // LDR x
                    (2, 2) => self.w(rt, (v as u32) as i32 as i64 as u64), // LDRSW
                    (3, 2) => {} // PRFM，忽略
                    _ => panic!("unimplemented load size={} opc={} insn={:#x}", size, opc, i),
                }
            } else {
                let v = match size {
                    0 => self.r(rt) & 0xFF,
                    1 => self.r(rt) & 0xFFFF,
                    2 => self.r32(rt) as u64,
                    _ => self.r(rt),
                };
                let b = match size {
                    0 => vec![v as u8],
                    1 => (v as u16).to_le_bytes().to_vec(),
                    2 => (v as u32).to_le_bytes().to_vec(),
                    _ => v.to_le_bytes().to_vec(),
                };
                if std::env::var("VELA_WMEM").is_ok() {
                    std::eprintln!("[W] pc={:#x} addr={:#x} v={:#x}", pc, addr, v);
                }
                mem.write(addr, &b);
                if std::env::var("VELA_WMEM").is_ok() { std::eprintln!("[XW] pc={:#x} addr={:#x}", pc, if false {0} else {addr}); }
            }
            if wb {
                self.set_r_or_sp(rn, addr);
            } else if sub == 0 && (i >> 10) & 0x3 == 0b01 {
                // post-index 回写
                let disp = sign_extend(((i >> 12) & 0x1FF) as i64, 9);
                let a = self.r_or_sp(rn);
                self.set_r_or_sp(rn, (a as i64 + disp) as u64);
            }
        }
        // ---- 最小 SIMD（NEON）：glibc 字符串/内存函数所需子集 ----
        // DUP (general)：dup vD.<T>, wN
        else if (i >> 24) & 0x3F == 0b001110 && (i >> 10) & 0x3F == 0b000011 && i & 0x8000_0000 == 0 && (i >> 21) & 1 == 0 {
            let q = (i >> 30) & 1;
            let imm5 = (i >> 16) & 0x1F;
            let esize = 1usize << imm5.trailing_zeros().min(3); // 00001→B 00010→H 00100→S 01000→D
            let rn = (i >> 5) & 0x1F;
            let rd = i & 0x1F;
            let src = self.r(rn).to_le_bytes();
            let n = if q == 1 { 16 } else { 8 };
            let mut out = [0u8; 16];
            let mut off = 0;
            while off < n {
                out[off..off + esize].copy_from_slice(&src[..esize]);
                off += esize;
            }
            self.q[rd as usize][0] = u64::from_le_bytes(out[0..8].try_into().unwrap());
            self.q[rd as usize][1] = u64::from_le_bytes(out[8..16].try_into().unwrap());
        }
        // CMEQ #0 / CMLE #0（零立即数变体）：0x0E209800=cmeq v0.8b, v0.8b, #0
        else if i & 0xBFE0_FC00 == 0x0E20_9800 && (i >> 16) & 0x1F == 0 {
            let q = (i >> 30) & 1;
            let sz = (i >> 22) & 3;
            let rn = (i >> 5) & 0x1F;
            let rd = i & 0x1F;
            let u = (i >> 29) & 1; // 0=CMEQ #0（==0），1=CMLE #0（<=0，即无符号全1或带符号<=0）
            let e = 1usize << sz;
            let nb = if q == 1 { 16 } else { 8 };
            let mut a = [0u8; 16];
            a[..8].copy_from_slice(&self.q[rn as usize][0].to_le_bytes());
            a[8..].copy_from_slice(&self.q[rn as usize][1].to_le_bytes());
            let mut out = [0u8; 16];
            for k in 0..nb {
                let lane = &a[k..k + e];
                let hit = if u == 0 {
                    lane.iter().all(|&x| x == 0)
                } else {
                    // CMLE #0：带符号 <= 0
                    let sb = lane[0] & 0x80 != 0;
                    sb || lane.iter().all(|&x| x == 0)
                };
                if hit { for j in 0..e { out[k + j] = 0xFF; } }
            }
            self.q[rd as usize][0] = u64::from_le_bytes(out[0..8].try_into().unwrap());
            self.q[rd as usize][1] = u64::from_le_bytes(out[8..16].try_into().unwrap());
        }
        // EXT：vD = concat(vN, vM)[idx..]，idx 在 bits15-11，bit10=0，bits23-21=000
        // （汇编实测：6e010002=#0、6e014002=#8、6e017802=#15；BIT/BSL/BIF 的 b21_23 为 101/011/111）
        else if (i >> 24) & 0x3F == 0b101110
            && (i >> 21) & 7 == 0
            && i & 0x400 == 0
            && i & 0x8000_0000 == 0
        {
            let q = (i >> 30) & 1;
            let sz = (i >> 22) & 3; // .16b=00 .8b=01 .4h=10 .2s=11
            let rn = (i >> 5) & 0x1F;
            let rm = (i >> 16) & 0x1F;
            let rd = i & 0x1F;
            let idx = ((i >> 11) & 0x1F) as usize;
            let esz = 1usize << (if sz == 0 { 0 } else { sz + 1 }); // b:1 h:2 s:4
            let n = if q == 1 { 16 } else { 8 };
            let lanes = n / esz;
            let idx = idx / esz;
            let mut seq = [0u8; 32];
            seq[..8].copy_from_slice(&self.q[rn as usize][0].to_le_bytes());
            seq[8..16].copy_from_slice(&self.q[rn as usize][1].to_le_bytes());
            seq[16..24].copy_from_slice(&self.q[rm as usize][0].to_le_bytes());
            seq[24..].copy_from_slice(&self.q[rm as usize][1].to_le_bytes());
            let mut out = [0u8; 16];
            for k in 0..lanes {
                out[k * esz..k * esz + esz]
                    .copy_from_slice(&seq[(idx + k) * esz..(idx + k) * esz + esz]);
            }
            self.q[rd as usize][0] = u64::from_le_bytes(out[0..8].try_into().unwrap());
            self.q[rd as usize][1] = u64::from_le_bytes(out[8..16].try_into().unwrap());
        }
        // UMOV：mov xD, vN.d[idx] 等
        else if (i >> 24) & 0x3F == 0b001110 && (i >> 10) & 0x3F == 0b001111 && i & 0x8000_0000 == 0 {
            let q = (i >> 30) & 1;
            let imm5 = (i >> 16) & 0x1F;
            let rn = (i >> 5) & 0x1F;
            let rd = i & 0x1F;
            // imm5 = idx<<(log2(esize)+1) | 1<<log2(esize)：esize/idx 都由 imm5 解码
            // （bits23-22 恒为 0，不是 size 字段；D 形式仅 Q=1 合法）
            let tz = if imm5 == 0 { 0 } else { imm5.trailing_zeros() };
            let ebytes = 1usize << tz;
            let idx = (imm5 as usize) >> (tz + 1);
            let _ = q;
            let mut bytes = [0u8; 8];
            let lo = self.q[rn as usize][0].to_le_bytes();
            let hi = self.q[rn as usize][1].to_le_bytes();
            let base = idx * ebytes;
            for k in 0..ebytes {
                bytes[k] = if base + k < 8 { lo[base + k] } else { hi[base + k - 8] };
            }
            let val = u64::from_le_bytes(bytes);
            if ebytes == 8 { self.w(rd, val) } else { self.w32(rd, val as u32) }
        }
        // INS (general)：mov vD.<T>[idx], wN（bits23-21=000，否则会与 AND/BIC/ORR 向量冲突）
        else if (i >> 24) & 0x3F == 0b001110 && (i >> 10) & 0x3F == 0b000111 && (i >> 21) & 7 == 0 && i & 0x8000_0000 == 0 {
            let imm5 = (i >> 16) & 0x1F;
            // INS (general)：imm5 = idx<<(log2(esize)+1) | 1<<log2(esize)；esize 由 imm5 最低置位定
            let tz = if imm5 == 0 { 0 } else { imm5.trailing_zeros() };
            let sz = tz; // 0=B 1=H 2=S 3=D
            let rn = (i >> 5) & 0x1F;
            let rd = i & 0x1F;
            let ebytes = match sz { 0 => 1, 1 => 2, 2 => 4, _ => 8 };
            let idx = (imm5 as usize) >> (sz + 1);
            let src = self.r(rn).to_le_bytes();
            let mut lo = self.q[rd as usize][0].to_le_bytes();
            let mut hi = self.q[rd as usize][1].to_le_bytes();
            let base = idx * ebytes;
            for k in 0..ebytes {
                if base + k < 8 { lo[base + k] = src[k]; } else { hi[base + k - 8] = src[k]; }
            }
            self.q[rd as usize][0] = u64::from_le_bytes(lo);
            self.q[rd as usize][1] = u64::from_le_bytes(hi);
        }
        // INS (element→element)：Vd.T[dst] ← Vn.T[src]（U=1，bits23-21=000，bit15=0，bit10=1）
        // imm5 = 目标索引（(idx<<(sz+1)) | 1<<sz，低位连续 1），imm4 >> (3-sz) = 源索引
        else if (i >> 24) & 0x1F == 0b01110 && (i >> 21) & 7 == 0 && (i >> 29) & 1 == 1
            && (i >> 15) & 1 == 0 && i & 0x400 != 0 && (i >> 16) & 0x1F != 0 {
            let imm5 = (i >> 16) & 0x1F;
            let imm4 = (i >> 11) & 0xF;
            let sz = if imm5 == 0 { 0 } else { imm5.trailing_zeros().min(3) } as usize;
            let rn = (i >> 5) & 0x1F;
            let rd = i & 0x1F;
            let ebytes = 1usize << sz;
            let dst_idx = (imm5 as usize) >> (sz + 1);
            let src_idx = (imm4 as usize) >> sz;
            let src = self.q[rn as usize];
            let mut lo = self.q[rd as usize][0].to_le_bytes();
            let mut hi = self.q[rd as usize][1].to_le_bytes();
            let sbase = src_idx * ebytes;
            let dbase = dst_idx * ebytes;
            let mut bytes = [0u8; 8];
            for k in 0..ebytes {
                bytes[k] = if sbase + k < 8 { (src[0].to_le_bytes())[sbase + k] } else { (src[1].to_le_bytes())[sbase + k - 8] };
            }
            for k in 0..ebytes {
                if dbase + k < 8 { lo[dbase + k] = bytes[k]; } else { hi[dbase + k - 8] = bytes[k]; }
            }
            self.q[rd as usize][0] = u64::from_le_bytes(lo);
            self.q[rd as usize][1] = u64::from_le_bytes(hi);
        }
        // AND/BIC/ORR（向量，U=0 三同型）：bits15-10=000111，bits23-21=001 AND / 011 BIC / 101 ORR
        // （此前这些编码被误抓进 INS 分支，导致 glibc __strlen_asimd 等返回错误长度）
        else if (i >> 24) & 0x3F == 0b001110 && (i >> 10) & 0x3F == 0b000111 && i & 0x8000_0000 == 0 {
            let op21 = (i >> 21) & 7;
            let rd = i & 0x1F;
            let rn = (i >> 5) & 0x1F;
            let rm = (i >> 16) & 0x1F;
            let a = self.q[rn as usize];
            let b = self.q[rm as usize];
            let d = match op21 {
                0b001 => [a[0] & b[0], a[1] & b[1]],   // AND
                0b011 => [a[0] & !b[0], a[1] & !b[1]], // BIC
                0b101 => [a[0] | b[0], a[1] | b[1]],   // ORR
                _ => panic!("unimplemented logical vector opcode {:#x} insn={:#x}", op21, i),
            };
            self.q[rd as usize] = d;
        }
        // SIMD 单条 LDR/STR（128 位为主）
        // bits29-26=1111 的 SIMD ld/st（0x3C/0x3D/0x7C/0x7D 前缀等）bits25-24 ∈ {0,1}；
        // FP 标量指令（bits28-24=11110）中 bit29=1 的（FCMGE/FCMLE #0 等，grp26 也是 0xF）
        // bits25-24=10，须排除，否则 FCMGE Dd,Dn,#0 被静默当 load 吞掉
        // （libgcc uw_frame_state_for 依赖它，曾致 C++ 异常展开 PC 变垃圾 → abort）。
        else if (i >> 26) & 0xF == 0xF && (i >> 24) & 3 != 2
                 && (i & 0xFF80_0C00) != 0x7F00_0400 && (i & 0xFF80_0C00) != 0x5F00_0400 {
            let opc = (i >> 22) & 0x3;
            let rn = (i >> 5) & 0x1F;
            let rt = i & 0x1F;
            let sub = (i >> 24) & 0x3;
            let size = (i >> 30) & 0x3;
            let (bytes, is_load) = match (size, opc) {
                (0, 2) => (16usize, false), // STR Q
                (3, 2) => (8, true),        // LDR D
                (0, 3) => (16, true),       // LDR Q
                (s, o) => (1usize << s, o != 0), // STR/LDR B/H/S/D
            };
            let scale = bytes.trailing_zeros() as i64;
            let (addr, _wb) = if sub == 0b01 {
                let disp = (((i >> 10) & 0xFFF) as i64) << scale;
                ((self.r_or_sp(rn) as i64 + disp) as u64, 0i64)
            } else {
                let mode = (i >> 10) & 0x3;
                if mode == 0b00 {
                    let disp = sign_extend(((i >> 12) & 0x1FF) as i64, 9);
                    ((self.r_or_sp(rn) as i64 + disp) as u64, 0i64)
                } else if mode == 0b01 {
                    // post-index：用原地址，写回 base+imm9（未缩放符号扩展，STR Q,[x],#16 即 +16）
                    let disp = sign_extend(((i >> 12) & 0x1FF) as i64, 9);
                    (self.r_or_sp(rn), disp)
                } else if mode == 0b11 {
                    // pre-index：base+disp，写回 base+disp
                    let disp = sign_extend(((i >> 12) & 0x1FF) as i64, 9);
                    (
                        (self.r_or_sp(rn) as i64 + disp) as u64,
                        disp,
                    )
                } else if mode == 0b10 {
                    // 寄存器偏移：LDR/STR Dt, [Xn, Xm{, LSL #scale}]
                    let rm = (i >> 16) & 0x1F;
                    let ext = (i >> 13) & 0x3; // option bits15-13
                    let sh = (i >> 12) & 1;    // S 位
                    let mut b = self.r(rm);
                    if ext & 1 == 1 { b = (b as u32) as u64; } // UXTW
                    if sh == 1 { b <<= scale; }
                    ((self.r_or_sp(rn) as i64 + b as i64) as u64, 0i64)
                } else {
                    (self.r_or_sp(rn), 0i64)
                }
            };
            if _wb != 0 && rn != 31 {
                self.set_r_or_sp(rn, (self.r_or_sp(rn) as i64 + _wb) as u64);
            }
            // SIMD 单寄存器 ld/st 编码（size=bits31-30, opc=bits23-22，qemu 实测校准）：
            // opc=00 → STR（B/H/S/D，bytes=1<<size）；opc=01 → LDR（B/H/S/D）；
            // (size,opc)=(0,2)→STR Q 16B，(3,2)→LDR D 8B，(0,3)→LDR Q 16B。
            // 旧实现把 opc=1 一律当 load，导致 str d 变成读内存（fmov3 全 0 的根因）。
            let size = (i >> 30) & 0x3;
            let (bytes, is_load) = match (size, opc) {
                (0, 2) => (16usize, false), // STR Q
                (3, 2) => (8, true),        // LDR D
                (0, 3) => (16, true),       // LDR Q
                (s, o) => (1usize << s, o != 0), // STR/LDR B/H/S/D
            };
            if is_load {
                let b = mem_read(mem, addr, bytes);
                if std::env::var("VELA_SYSTRACE").is_ok() {
                    std::eprintln!("SIMDLDR rt={} addr={:#x} bytes={} data={:02x?}", rt, addr, bytes, &b[..bytes.min(16)]);
                }
                // 不足 8 字节（B/H/S）零填充，再读入低字节
                let mut pad = [0u8; 16];
                pad[..b.len()].copy_from_slice(&b);
                self.q[rt as usize][0] = u64::from_le_bytes(pad[0..8].try_into().unwrap());
                if bytes == 16 {
                    self.q[rt as usize][1] = u64::from_le_bytes(pad[8..16].try_into().unwrap());
                }
            } else {
                if std::env::var("VELA_TRACE").is_ok() {
                    eprintln!("simd str rt={} rn={} addr={:#x} x0={:#x}", rt, rn, addr, self.x[0]);
                }
                let mut b = self.q[rt as usize][0].to_le_bytes().to_vec();
                if bytes == 16 {
                    b.extend(self.q[rt as usize][1].to_le_bytes());
                }
                b.truncate(bytes);
                if std::env::var("VELA_WMEM").is_ok() {
                    std::eprintln!("[VSTUR] pc={:#x} addr={:#x} head={}", pc, addr, b.iter().rev().take(8).map(|x| format!("{:02x}", x)).collect::<String>());
                }
                mem.write(addr, &b);
                if std::env::var("VELA_WMEM").is_ok() { std::eprintln!("[XW] pc={:#x} addr={:#x}", pc, if false {0} else {addr}); }
            }
        }
        // LD1/ST1（multiple structures）：0Q001100 01000000 0L00 opc Rn Rt
        // opc=bits15-12：LD1: 0111(1reg) 1010(2reg) 0110(3reg) 0010(4reg)；ST1: 1110(1reg) 1010 0110 0010
        else if (i >> 24) & 0xBF == 0x0C && (i >> 21) & 1 == 0 {
            let q = (i >> 30) & 1;
            let post = (i >> 23) & 1;
            let is_load = (i >> 22) & 1;
            let rm = (i >> 16) & 0x1F;
            let rn = (i >> 5) & 0x1F;
            let rt = i & 0x1F;
            // opc：0111=1reg 1010=2reg 0110=3reg 0010=4reg（LD/ST 同码，L 位区分读写）
            let nregs: usize = match (i >> 12) & 0xF {
                0b0111 => 1,
                0b1010 => 2,
                0b0110 => 3,
                0b0010 | 0b0000 => 4,
                _ => panic!("unimplemented ld/st multi opc={:#x} insn={:#x}", (i >> 12) & 0xF, i),
            };
            let bytes = if q == 1 { 16 } else { 8 };
            let base = self.r_or_sp(rn);
            for k in 0..nregs {
                let t = ((rt as usize) + k) & 0x1F;
                let a = base + (k * bytes) as u64;
                if is_load == 1 {
                    let b = mem_read(mem, a, bytes);
                    self.q[t][0] = u64::from_le_bytes(b[0..8].try_into().unwrap());
                    self.q[t][1] = u64::from_le_bytes(b[8..16].try_into().unwrap());
                } else {
                    let mut b = self.q[t][0].to_le_bytes().to_vec();
                    b.extend_from_slice(&self.q[t][1].to_le_bytes());
                    b.truncate(bytes);
                    if std::env::var("VELA_WMEM").is_ok() {
                        std::eprintln!("[W] pc={:#x} addr={:#x} v={:#x}", pc, a, u64::from_le_bytes(b[..8].try_into().unwrap()));
                    }
                    mem.write(a, &b);
                }
            }
            if post == 1 {
                let total = (nregs * bytes) as u64;
                let inc = if rm == 0x1F { total } else { self.r(rm) };
                if rn != 31 { self.set_r_or_sp(rn, base.wrapping_add(inc)); }
            }
        }
        // SIMD load/store single structure（lane + replicate）：0Q001100 0L R 00000 opc S size2 Rn Rt
        else if (i >> 24) & 0xBF == 0x0D {
            let q = (i >> 30) & 1;
            let is_load = (i >> 22) & 1;
            let opc = (i >> 13) & 0x7;
            let ss = (i >> 12) & 1;
            let sz2 = (i >> 10) & 0x3;
            let rm = (i >> 16) & 0x1F;
            let rn = (i >> 5) & 0x1F;
            let rt = i & 0x1F;
            let replic = (opc & 0x6) == 0x6 && is_load == 1; // LD1R/LD2R/LD3R/LD4R
            let nregs: usize = if replic {
                (1 + (opc & 1) as usize) + ((i >> 21) & 1) as usize
            } else {
                1 + ((i >> 21) & 1) as usize + 2 * (opc & 1) as usize
            };
            let esz: usize = if replic {
                match sz2 { 0 => 1, 1 => 2, 2 => 4, _ => 8 }
            } else if opc & 0x4 != 0 {
                if sz2 == 1 { 8 } else { 4 }
            } else if opc & 0x2 != 0 { 2 } else { 1 };
            let lidx: usize = match esz {
                1 => (ss << 2 | sz2) as usize,
                2 => (ss << 1 | sz2 >> 1) as usize,
                4 => ss as usize,
                _ => q as usize,
            };
            let base = self.r_or_sp(rn);
            for k in 0..nregs {
                let t = ((rt as usize) + k) & 0x1F;
                let a = base + (k * esz) as u64;
                if is_load == 1 {
                    let b = mem_read(mem, a, esz);
                    if replic {
                        let mut v = [0u8; 16];
                        let mut off = 0usize;
                        while off < 16 { v[off..off + esz].copy_from_slice(&b[..esz]); off += esz; }
                        self.q[t][0] = u64::from_le_bytes(v[0..8].try_into().unwrap());
                        self.q[t][1] = u64::from_le_bytes(v[8..16].try_into().unwrap());
                    } else {
                        let off = lidx * esz;
                        let cur = self.q[t];
                        let mut v = [0u8; 16];
                        v[0..8].copy_from_slice(&cur[0].to_le_bytes());
                        v[8..16].copy_from_slice(&cur[1].to_le_bytes());
                        v[off..off + esz].copy_from_slice(&b[..esz]);
                        self.q[t][0] = u64::from_le_bytes(v[0..8].try_into().unwrap());
                        self.q[t][1] = u64::from_le_bytes(v[8..16].try_into().unwrap());
                    }
                } else {
                    let off = lidx * esz;
                    let cur = self.q[t];
                    let mut v = [0u8; 16];
                    v[0..8].copy_from_slice(&cur[0].to_le_bytes());
                    v[8..16].copy_from_slice(&cur[1].to_le_bytes());
                    mem.write(a, &v[off..off + esz]);
                    if std::env::var("VELA_WMEM").is_ok() { std::eprintln!("[XW] pc={:#x} addr={:#x}", pc, if false {0} else {a}); }
                }
            }
            if (i >> 23) & 1 == 1 {
                let total = (nregs * esz) as u64;
                let inc = if rm == 0x1F { total } else { self.r(rm) };
                if rn != 31 { self.set_r_or_sp(rn, base.wrapping_add(inc)); }
            }
        }
        // SWP/LDADD/LDSET 等 LSE 原子（grp24=0x38，bit21=1，bit11=0 区别于寄存器偏移 LDR/STR(=1)；A/R 位只影响序，忽略）
        else if (i >> 24) & 0x3F == 0x38 && (i >> 21) & 1 == 1 && (i >> 11) & 1 == 0 {
            let size = (i >> 30) & 3;
            let v = (i >> 16) & 0x1F; // 源（写入值）
            let t = i & 0x1F;         // 结果（旧值）
            let rn = (i >> 5) & 0x1F;
            let addr = self.r_or_sp(rn);
            let sz = bytes_of(size);
            let old = read_int(&mem_read(mem, addr, sz));
            let opc = (i >> 10) & 0x3F;
            if std::env::var("VELA_SYSTRACE").is_ok() {
                std::eprintln!("SWPLD addr={:x} old={:x} opc={:o} size={} pc={:#x}", addr, old, opc, size, pc);
            }
            let nv = if opc == 0b100000 {
                self.r(v) // SWP
            } else {
                // LDADD/LDCLR/LDEOR/LDSET/LDMAX/LDMIN/LDUMAX/LDUMIN（按 32/16/8 位宽度截断）
                let sv = if size == 3 { self.r(v) } else if size == 2 { self.r(v) & 0xFFFF_FFFF } else if size == 1 { self.r(v) & 0xFFFF } else { self.r(v) & 0xFF };
                let oldn = old;
                // 有符号 min/max：按操作数宽度符号扩展后再比较；无符号比较前 oldn 也要按宽度掩码
                let sex = |x: u64| -> i64 {
                    match size { 2 => x as u32 as i32 as i64, 1 => x as u16 as i16 as i64, 0 => x as u8 as i8 as i64, _ => x as i64 }
                };
                let res: u64 = match opc {
                    0b000000 => oldn.wrapping_add(sv),                 // LDADD
                    0b000100 => oldn & !sv,                            // LDCLR
                    0b001000 => oldn ^ sv,                             // LDEOR
                    0b001100 => oldn | sv,                             // LDSET
                    0b010000 => { let (a, b) = (sex(oldn), sex(sv)); if a < b { oldn } else { sv } }          // LDMAX
                    0b010100 => { let (a, b) = (sex(oldn), sex(sv)); if a > b { oldn } else { sv } }          // LDMIN
                    0b011000 => { let m = if size==3 {!0u64} else if size==2 {0xFFFF_FFFF} else if size==1 {0xFFFF} else {0xFF}; if (oldn & m) < sv { oldn & m } else { sv } },     // LDUMAX
                    0b011100 => { let m = if size==3 {!0u64} else if size==2 {0xFFFF_FFFF} else if size==1 {0xFFFF} else {0xFF}; if (oldn & m) > sv { oldn & m } else { sv } },     // LDUMIN
                    _ => panic!("LSE atomic opcode {:#x} insn={:#x}", opc, i),
                };
                let m: u64 = match size { 3 => !0u64, 2 => 0xFFFF_FFFF, 1 => 0xFFFF, _ => 0xFF };
                (res & m) | (oldn & !m)
            };
            if std::env::var("VELA_MOPSDBG").is_ok() { std::eprintln!("[LSE] pc={:#x} insn={:#x} t={} v={} addr={:#x} old={:#x} nv={:#x}", pc, i, t, v, addr, old, nv); }
            let nb = nv.to_le_bytes();
            mem.write(addr, &nb[..sz]);
            if std::env::var("VELA_WMEM").is_ok() { std::eprintln!("[XW] pc={:#x} addr={:#x}", pc, if false {0} else {addr}); }
            match size {
                3 => self.w(t, old),
                2 => self.w32(t, old as u32),
                1 => self.w32(t, old as u32 & 0xFFFF),
                _ => self.w32(t, old as u32 & 0xFF),
            }
        }
        // 独占/顺序 load-store：LDXR/LDAXR/LDAR (L=1)、STXR/STLXR/STLR (L=0)
        else if (i >> 24) & 0x3F == 8 && (i >> 23) & 1 == 1 && (i >> 21) & 1 == 1 && (i >> 16) & 0x1F == 0x1F {
            // LDAR/LDARB/LDARH（bit23=1,bit21=1,bits20-16=11111）：普通 acquire 加载
            let size = (i >> 30) & 3;
            let rt = i & 0x1F;
            let rn = (i >> 5) & 0x1F;
            let addr = self.r_or_sp(rn);
            let v = read_int(&mem_read(mem, addr, bytes_of(size)));
            match size {
                3 => self.w(rt, v),
                2 => self.w32(rt, v as u32),
                1 => self.w(rt, v & 0xFFFF),
                _ => self.w(rt, v & 0xFF),
            }
        }
        else if (i >> 24) & 0x3F == 8 && (i >> 21) & 1 == 1 && (i >> 16) & 0x1F != 0x1F {
            // CAS/CASA/CASL/CASAL（LSE，全尺寸）。qemu 对拍实锤字段：
            // bits20-16 = 期望值/旧值结果（casa x0,x1,[x2] 中 x0=expected），
            // bits4-0 = 相等时写入的新值（x1=new）。与 SWP/LDADD 的字段分工不同！
            let size = (i >> 30) & 3;
            let t = (i >> 16) & 0x1F; // 期望/结果
            let v = i & 0x1F;         // 新值
            let rn = (i >> 5) & 0x1F;
            let addr = self.r_or_sp(rn);
            let sz = bytes_of(size);
            let old = read_int(&mem_read(mem, addr, sz));
            let cmpv = if size == 3 { self.r(t) } else if size == 2 { self.r(t) & 0xFFFF_FFFF } else if size == 1 { self.r(t) & 0xFFFF } else { self.r(t) & 0xFF };
            if std::env::var("VELA_SYSTRACE").is_ok() {
                std::eprintln!("CAS addr={:x} old={:x} cmpv={:x} eq={} pc={:#x} lr={:#x}", addr, old, cmpv, cmpv == old, pc, self.x[30]);
            }
            if cmpv == old {
                let nv = self.r(v);
                let nb: Vec<u8> = if size == 3 { nv.to_le_bytes().to_vec() } else if size == 2 { (nv as u32).to_le_bytes().to_vec() } else if size == 1 { (nv as u16).to_le_bytes().to_vec() } else { vec![nv as u8] };
                mem.write(addr, &nb);
            }
            match size {
                3 => self.w(t, old),
                2 => self.w32(t, old as u32),
                1 => self.w32(t, old as u32 & 0xFFFF),
                _ => self.w32(t, old as u32 & 0xFF),
            }
        }
        else if (i >> 24) & 0x3F == 8 && (i >> 21) & 1 == 0 {
            // LDAR/STLR/LDARB 等（bits20-16=11111）
            let size = (i >> 30) & 3;
            let l = (i >> 22) & 1;
            let rs = (i >> 16) & 0x1F;
            let rn = (i >> 5) & 0x1F;
            let rt = i & 0x1F;
            let addr = self.r_or_sp(rn);
            if std::env::var("VELA_SYSTRACE").is_ok() {
                std::eprintln!("XA addr={:x} l={} size={} rt={} pc={:#x}", addr, l, size, rt, pc);
            }
            if l == 1 {
                let b = mem_read(mem, addr, bytes_of(size));
                let v = read_int(&b);
                match size {
                    3 => self.w(rt, v),
                    2 => self.w32(rt, v as u32),
                    1 => self.w(rt, v & 0xFFFF),
                    _ => self.w(rt, v & 0xFF),
                }
            } else {
                let mut b = self.r(rt).to_le_bytes().to_vec();
                b.truncate(bytes_of(size));
                if std::env::var("VELA_WMEM").is_ok() { std::eprintln!("[STXR] pc={:#x} addr={:#x}", pc, addr); }
                mem.write(addr, &b);
                if std::env::var("VELA_WMEM").is_ok() { std::eprintln!("[XW] pc={:#x} addr={:#x}", pc, if false {0} else {addr}); }
                // STXR/STLXR：Rs=0 表示成功（单线程恒成功）
                if rs != 0x1F {
                    self.w32(rs, 0);
                }
            }
        }
        // CMEQ（向量，寄存器版）：U=1 op21=1 opcode=100011
        else if i & 0xBFE0_FC00 == 0x2E20_8C00 || i & 0xBFE0_FC00 == 0x0E20_8C00 || i & 0xBFE0_FC00 == 0x4E20_8C00 {
            let q = (i >> 30) & 1;
            let sz = (i >> 22) & 3;
            let rn = (i >> 5) & 0x1F;
            let rm = (i >> 16) & 0x1F;
            let rd = i & 0x1F;
            let e = 1usize << sz;
            let n = if q == 1 { 16 } else { 8 };
            let mut a = [0u8; 16];
            let mut b = [0u8; 16];
            a[..8].copy_from_slice(&self.q[rn as usize][0].to_le_bytes());
            a[8..].copy_from_slice(&self.q[rn as usize][1].to_le_bytes());
            let mut c = [0u8; 16];
            c[..8].copy_from_slice(&self.q[rm as usize][0].to_le_bytes());
            c[8..].copy_from_slice(&self.q[rm as usize][1].to_le_bytes());
            if std::env::var("VELA_SYSTRACE").is_ok() {
                std::eprintln!("CMEQ q={} rn={} rm={} a={:02x?} c={:02x?}", q, rn, rm, &a[..16], &c[..16]);
            }
            let mut out = [0u8; 16];
            // U=1: CMEQ（逐 lane 相等）；U=0: CMTST（(a & b) != 0，qemu 实测）
            let u = (i >> 29) & 1;
            let nl = if q == 1 { 16 } else { 8 } / e;
            for k in 0..nl {
                let hit = if u == 0 {
                    a[k * e..k * e + e].iter().zip(&c[k * e..k * e + e]).any(|(x, y)| x & y != 0)
                } else {
                    a[k * e..k * e + e] == c[k * e..k * e + e]
                };
                if hit { for j in 0..e { out[k * e + j] = 0xFF; } }
            }
            self.q[rd as usize][0] = u64::from_le_bytes(out[0..8].try_into().unwrap());
            self.q[rd as usize][1] = u64::from_le_bytes(out[8..16].try_into().unwrap());
            let _ = (&a, &b);
        }
        // CMLE（向量）：vN <= 0 → 全 1（汇编实测 6e2098a2=cmle v.16b：opcode 100110，bit21=0）
        else if i & 0xBFE0_FC00 == 0x2E20_9800 && (i >> 16) & 0x1F == 0 {
            let q = (i >> 30) & 1;
            let sz = (i >> 22) & 3;
            let rn = (i >> 5) & 0x1F;
            let rd = i & 0x1F;
            let esz = 1usize << sz.max(0); // b:1 h:2 s:4（d 不常用，暂 8→sz=3 时 8）
            let esz = if sz == 3 { 8 } else { esz };
            let mut seq = [0u8; 16];
            seq[..8].copy_from_slice(&self.q[rn as usize][0].to_le_bytes());
            seq[8..].copy_from_slice(&self.q[rn as usize][1].to_le_bytes());
            let mut out = [0u8; 16];
            for k in 0..(if q == 1 { 16 } else { 8 }) / esz {
                let lane = &seq[k * esz..k * esz + esz];
                let v = read_int(lane);
                let sv = match esz {
                    1 => (v as u8) as i8 as i64,
                    2 => (v as u16) as i16 as i64,
                    4 => (v as u32) as i32 as i64,
                    _ => v as i64,
                };
                if sv <= 0 {
                    for j in 0..esz {
                        out[k * esz + j] = 0xFF;
                    }
                }
            }
            self.q[rd as usize][0] = u64::from_le_bytes(out[0..8].try_into().unwrap());
            self.q[rd as usize][1] = u64::from_le_bytes(out[8..16].try_into().unwrap());
        }
        // CMHI / CMHS（向量，无符号比较）
        else if i & 0xBFE0_FC00 == 0x2E20_3C00 || i & 0xBFE0_FC00 == 0x2E20_3400 {
            // 汇编器实测：cmhs=…3C63（opcode 111100）、cmhi=…3463（opcode 110101）
            // bit29(U)=1 → 无符号（CMHS/CMHI），=0 → 有符号（CMGE/CMGT）
            let q = (i >> 30) & 1;
            let sz = (i >> 22) & 3;
            let u = (i >> 29) & 1;
            let rn = (i >> 5) & 0x1F;
            let rm = (i >> 16) & 0x1F;
            let rd = i & 0x1F;
            let e = 1usize << sz;
            let strict = i & 0xBFE0_FC00 == 0x2E20_3400; // CMHI/CMGT: 严格大于
            let mut av = [0u8; 16];
            av[..8].copy_from_slice(&self.q[rn as usize][0].to_le_bytes());
            av[8..].copy_from_slice(&self.q[rn as usize][1].to_le_bytes());
            let mut bv = [0u8; 16];
            bv[..8].copy_from_slice(&self.q[rm as usize][0].to_le_bytes());
            bv[8..].copy_from_slice(&self.q[rm as usize][1].to_le_bytes());
            let mut out = [0u8; 16];
            for k in 0..(if q == 1 { 16 } else { 8 }) {
                let cmp = if u == 1 {
                    // 无符号逐字节
                    if strict { av[k] > bv[k] } else { av[k] >= bv[k] }
                } else {
                    let (a, b) = ((av[k] as i8) as i32, (bv[k] as i8) as i32);
                    if strict { a > b } else { a >= b }
                };
                if cmp {
                    out[k] = 0xFF;
                }
            }
            self.q[rd as usize][0] = u64::from_le_bytes(out[0..8].try_into().unwrap());
            self.q[rd as usize][1] = u64::from_le_bytes(out[8..16].try_into().unwrap());
        }
        // CMEQ #0 / CMLE #0（零立即数变体）：0x0E209800=cmeq v0.8b, v0.8b, #0
        else if i & 0xBFE0_FC00 == 0x0E20_9800 && (i >> 16) & 0x1F == 0 {
            let q = (i >> 30) & 1;
            let sz = (i >> 22) & 3;
            let rn = (i >> 5) & 0x1F;
            let rd = i & 0x1F;
            let u = (i >> 29) & 1; // 0=CMEQ #0（==0），1=CMLE #0（<=0，即无符号全1或带符号<=0）
            let e = 1usize << sz;
            let nb = if q == 1 { 16 } else { 8 };
            let mut a = [0u8; 16];
            a[..8].copy_from_slice(&self.q[rn as usize][0].to_le_bytes());
            a[8..].copy_from_slice(&self.q[rn as usize][1].to_le_bytes());
            let mut out = [0u8; 16];
            for k in 0..nb {
                let lane = &a[k..k + e];
                let hit = if u == 0 {
                    lane.iter().all(|&x| x == 0)
                } else {
                    // CMLE #0：带符号 <= 0
                    let sb = lane[0] & 0x80 != 0;
                    sb || lane.iter().all(|&x| x == 0)
                };
                if hit { for j in 0..e { out[k + j] = 0xFF; } }
            }
            self.q[rd as usize][0] = u64::from_le_bytes(out[0..8].try_into().unwrap());
            self.q[rd as usize][1] = u64::from_le_bytes(out[8..16].try_into().unwrap());
        }
        // AdvSIMD 修正立即数（MOVI/MVNI/ORR/BIC/FMOV 向量版），qemu 实测校准：
        // grp24 ∈ {0x0F, 0x2F}（bit29=U），bit19=0（移位组 immh>=9 恒为 1），bits11-10=01
        else if ((i >> 24) & 0x3F == 0x0F || (i >> 24) & 0x3F == 0x2F)
            && (i >> 19) & 0xF == 0 // bits22-19 恒 0（立即数形式 imm8 只占 bits18-16/bits11-9；移位组 bit19 起 ≠0）
            && matches!((i >> 10) & 0x3F,
                0b11101 | 0b11111 | 0b110111
                // shift 形式（bits11-10=01）：.4s LSL 0/8/16/24 = cmode 0/2/4/6，.8h LSL 0/8 = cmode 1000/1010
                | 0b000001 | 0b000101 | 0b001001 | 0b001101 | 0b010001 | 0b010101 | 0b011001 | 0b100001 | 0b101001
                // 字节填充形式：cmode=1110 op=0(MOVI .16b)/op=1(BIC .16b)
                | 0b111001 | 0b111011
                // MSL 形式：cmode=110x/101x（.4s MSL8/16，op=0 MOVI/ORR、op=1 MVNI/BIC）
                | 0b110001 | 0b110101 | 0b100011 | 0b100001 | 0b100101 | 0b101101
                // FMOV 向量填充：cmode=1111
                | 0b111101)
        {
            if std::env::var("VELA_IMMDBG").is_ok() { eprintln!("[IMM] hit pc={:#x} insn={:#010x} cmode={:x} u={} q={}", pc, i, (i>>12)&0xF, (i>>29)&1, (i>>30)&1); }
            let q = (i >> 30) & 1;
            let u = (i >> 29) & 1; // 0x0F=MOVI/ORR；0x2F=MVNI/BIC/FMOV(2d)
            let a = (i >> 18) & 1; // FMOV 符号位
            let b17 = (i >> 17) & 1;
            let b16 = (i >> 16) & 1;
            let cmode = (i >> 12) & 0xF;
            let imm8 = (((i >> 16) & 0x7) << 5) | ((i >> 5) & 0x1F);
            let b9 = (i >> 9) & 1;
            let rd = i & 0x1F;
            // lane 值与元素大小
            let (esz, val): (usize, u64) = match cmode {
                0xF => {
                    // FMOV 向量立即数，qemu 实测校准（/tmp/fmvsweep 48 组 + /tmp/fmov3 8 组）：
                    // f64: 符号=bit18，exp = 1024 + 2*signed2(bits17:16) + bit9，尾数 = bits8:5 << 48
                    // f32: exp = (b17 ? 124 : 128) + 2*b16 + b9（现有实现经 fp/fmovtest 对拍验证）
                    if u == 1 && q == 1 {
                        let bc = ((i >> 16) & 3) as i64;
                        let bc = if bc >= 2 { bc - 4 } else { bc }; // 2 位有符号
                        let exp = (1024i64 + 2 * bc + b9 as i64) as u64;
                        let v = ((a as u64) << 63) | (exp << 52) | ((((i >> 5) & 0xF) as u64) << 48);
                        if std::env::var("VELA_IMMDBG").is_ok() {
                            eprintln!("[IMM64] i={:#010x} bc={} b9={} a={} exp={} v={:#018x}", i, bc, b9, a, exp, v);
                        }
                        (8, v)
                    } else {
                        let exp = (if b17 == 1 { 124u64 } else { 128 }) + 2 * b16 as u64 + b9 as u64;
                        let v = ((a as u64) << 31) | (exp << 23);
                        (4, v)
                    }
                }
                0xE => {
                    // u=0: MOVI .16B 字节填充；u=1: MOVI Dd/.2D mask 展开
                    //（imm8 每个比特 → 一字节 0xFF/0x00，byte k = bit k；
                    //  qemu 实测 0x2f07e600(imm8=0xF0) → d0=0xFFFFFFFF00000000，
                    //  0x4f07e600 → 0xF0F0F0F0F0F0F0F0）
                    if u == 1 {
                        let mut m = 0u64;
                        for k in 0..8 {
                            if (imm8 >> k) & 1 == 1 { m |= 0xFFu64 << (8 * k); }
                        }
                        (8, m)
                    } else {
                        (1, imm8 as u64)
                    }
                }
                0xC => (4, ((imm8 as u64) << 8) | 0xFF), // MSL 8
                0xD => (4, ((imm8 as u64) << 16) | 0xFFFF), // MSL 16
                _ => {
                    // cmode<2:1> 定 shift；cmode<3:0> 定 esz
                    let (esz, sh): (usize, u64) = if cmode < 8 {
                        (4, ((cmode >> 1) as u64) * 8)
                    } else {
                        (2, (((cmode >> 1) & 1) as u64) * 8)
                    };
                    (esz, (imm8 as u64) << sh)
                }
            };
            // 语义：u=0: cmode 偶=MOVI(lane=val)，奇=ORR(|=)；u=1: 奇=BIC(&=~)，偶=MVNI(=~val)
            let total = if q == 1 { 16usize } else { 8 };
            let count = total / esz;
            // 逐 lane 处理（按字节缓冲）。MOVI/MVNI/FMOV/MOVI-D 是覆盖写：整个 Vd 清零后
            // 只填低 total 字节（q=0 时高 8 字节必须为 0，qemu 实测）；ORR/BIC 才读改写。
            let mut bytes = [0u8; 16];
            if cmode & 1 == 1 {
                for (idx, w) in self.q[rd as usize].iter().enumerate() {
                    bytes[idx * 8..idx * 8 + 8].copy_from_slice(&w.to_le_bytes());
                }
            }
            for k in 0..count {
                let off = k * esz;
                let cur = read_int(&bytes[off..off + esz]);
                let nv = if cmode == 0xF || (u == 0 && cmode & 1 == 0) || (cmode == 0xE && u == 1) {
                    val // MOVI / FMOV：直接写入（含 MOVI .2d 零填充，u=1 时 0x6F 前缀）
                } else if u == 0 {
                    cur | val // ORR
                } else if cmode & 1 == 1 {
                    cur & !val // BIC
                } else {
                    !val // MVNI
                };
                let b = nv.to_le_bytes();
                bytes[off..off + esz].copy_from_slice(&b[..esz]);
            }
            self.q[rd as usize][0] = u64::from_le_bytes(bytes[0..8].try_into().unwrap());
            self.q[rd as usize][1] = u64::from_le_bytes(bytes[8..16].try_into().unwrap());
            if std::env::var("VELA_IMMDBG").is_ok() {
                eprintln!("[IMMWR] rd={} q0={:#x} q1={:#x}", rd, self.q[rd as usize][0], self.q[rd as usize][1]);
            }
        }
        // SUDOT（向量非索引形式，GNU objdump 误标为 "sudot ... [0]"）：
        // acc[j] += Σ_{k=0..3} s8(Vn[4j+k]) * u8(Vm[4j+k])（qemu 实测：
        // Vn=1s Vm={2,3,4,5} → 14；Vn={0x80,1,2,3} Vm=1s → -122）
        // 编码 gate：q=1,u=1,grp24=0x0F,bits15-10=111100
        else if i & 0xFFE0_FC00 == 0x4F00_F000 {
            let rd = i & 0x1F;
            let rn = (i >> 5) & 0x1F;
            let rm = (i >> 16) & 0x1F;
            let a = [self.q[rn as usize][0].to_le_bytes(), self.q[rn as usize][1].to_le_bytes()];
            let b = [self.q[rm as usize][0].to_le_bytes(), self.q[rm as usize][1].to_le_bytes()];
            let flat = |m: &[[u8; 8]; 2], k: usize| -> u8 { if k < 8 { m[0][k] } else { m[1][k - 8] } };
            let mut out = [0u8; 16];
            out[0..8].copy_from_slice(&self.q[rd as usize][0].to_le_bytes());
            out[8..].copy_from_slice(&self.q[rd as usize][1].to_le_bytes());
            for j in 0..4usize {
                let mut s: i32 = i32::from_le_bytes(out[j * 4..j * 4 + 4].try_into().unwrap());
                for k in 0..4usize {
                    let av = (flat(&a, j * 4 + k) as i8) as i32;
                    let bv = flat(&b, j * 4 + k) as i32;
                    s = s.wrapping_add(av * bv);
                }
                out[j * 4..j * 4 + 4].copy_from_slice(&s.to_le_bytes());
            }
            self.q[rd as usize][0] = u64::from_le_bytes(out[0..8].try_into().unwrap());
            self.q[rd as usize][1] = u64::from_le_bytes(out[8..16].try_into().unwrap());
        }
        // BIT/BIF/BSL（向量位选择）：grp24=0x2E，opcode bits15-11=00011，qemu 实测：
        // BIT: Vd=(Vn&Vm)|(Vd&~Vm)  BIF: Vd=(Vn&~Vm)|(Vd&Vm)  BSL: Vd=(Vd&Vn)|(~Vd&Vm)
        else if (i >> 24) & 0x3F == 0x2E && (i >> 11) & 0x1F == 0b00011 {
            let rd = i & 0x1F;
            let rn = (i >> 5) & 0x1F;
            let rm = (i >> 16) & 0x1F;
            let (dn, dv) = (self.q[rn as usize], self.q[rd as usize]);
            let mv = self.q[rm as usize];
            let mut d = dv;
            match (i >> 21) & 7 {
                0b001 => {
                    // EOR（向量异或，编码与 BIT 族 opcode 相邻）
                    let mut d = dn;
                    let m = mv;
                    for k in 0..2 {
                        d[k] = dn[k] ^ m[k];
                    }
                    self.q[rd as usize] = d;
                    return Some(pc + 4);
                }
                0b101 => {
                    // BIT
                    for k in 0..2 { d[k] = (dn[k] & mv[k]) | (dv[k] & !mv[k]); }
                }
                0b111 => { // BIF
                    for k in 0..2 { d[k] = (dn[k] & !mv[k]) | (dv[k] & mv[k]); }
                }
                0b011 => { // BSL
                    for k in 0..2 { d[k] = (dv[k] & dn[k]) | (!dv[k] & mv[k]); }
                }
                _ => panic!("bit family opcode {:#x} insn={:#x}", (i >> 21) & 7, i),
            }
            self.q[rd as usize] = d;
        }
        // 标量位移（立即数）：SSHR/USHR (scalar, bit28=1)
        else if (i & 0xFF80_0C00) == 0x7F00_0400 || (i & 0xFF80_0C00) == 0x5F00_0400 {
            let u = (i >> 29) & 1;
            let immh = (i >> 19) & 0xF;
            let imm7 = (i >> 16) & 0x7F; // immh:immb
            let opcode = (i >> 10) & 0x3F;
            let rn = (i >> 5) & 0x1F;
            let rd = i & 0x1F;
            if opcode == 0b000001 && immh >= 8 { // 64-bit 标量
                let shift = 128 - ((immh as usize) << 3 | imm7 as usize);
                let v = self.q[rn as usize][0];
                let r = if u == 1 { v >> shift } else { ((v as i64) >> shift) as u64 };
                self.q[rd as usize][0] = r;
                self.q[rd as usize][1] = 0;
            } else {
                panic!("scalar shift unimplemented opcode={:#x} immh={:#x} insn={:#x}", opcode, immh, i);
            }
        }
        // // 向量位移（立即数）：SSHR/USHR (op=000001)、SHRN/USHLL 类 (op=100001)
        else if i & 0x9F80_0C00 == 0x0F00_0400 {
            let q = (i >> 30) & 1;
            let u = (i >> 29) & 1;
            let immh = (i >> 19) & 0xF;
            // esz 由 immh 前导零决定（0001→1B, 0011→2B, 0111→4B, 1111→8B）
            let esz: usize = if immh == 0 { 16 } else { 1usize << (3 - (immh.leading_zeros() as usize - 28)) };
            let imm7 = (i >> 16) & 0x7F; // immh:immb 7 位
            let opcode = (i >> 10) & 0x3F;
            let rn = (i >> 5) & 0x1F;
            let rd = i & 0x1F;
            let n = if q == 1 { 16 } else { 8 };
            let mut a = [0u8; 16];
            a[..8].copy_from_slice(&self.q[rn as usize][0].to_le_bytes());
            a[8..].copy_from_slice(&self.q[rn as usize][1].to_le_bytes());
            let mut out = [0u8; 16];
            let rdz = |b: &[u8]| -> u64 { let mut x = [0u8; 8]; x[..b.len()].copy_from_slice(b); u64::from_le_bytes(x) };
            let lanes = if q == 1 { 16 } else { 8 } / esz;
            match opcode {
                0b000001 => {
                    // SSHR (U=0) / USHR (U=1)：右移；沙盒工具链实测 shift = esz*16 - immh:immb
                    let shift = (esz * 16).checked_sub(imm7 as usize).unwrap_or(0);
                    for k in 0..lanes {
                        let src = &a[k * esz..k * esz + esz];
                        let v = read_int(src);
                        let v = if u == 0 {
                            let sv = match esz { 1 => (v as u8) as i8 as i64, 2 => (v as u16) as i16 as i64, 4 => (v as u32) as i32 as i64, _ => v as i64 };
                            let sv = if sv < 0 { sv >> shift } else { (sv as u64 >> shift) as i64 };
                            sv as u64
                        } else {
                            v >> shift
                        };
                        let b = if esz == 8 { v.to_le_bytes() } else { (v as u64).to_le_bytes() };
                        out[k * esz..k * esz + esz].copy_from_slice(&b[..esz]);
                    }
                }
                0b100001 => {
                    // SHRN（右移收窄）：宽 lane 右移后截断为 esz 字节；q=0 取低 8 lane、q=1 取高 8 lane，结果 8 字节，rd 高 8 字节不变
                    let shift = (esz * 16).checked_sub(imm7 as usize).unwrap_or(0);
                    let off = if q == 1 { 8 } else { 0 };
                    for k in 0..(8 / esz) {
                        let src = &a[off + k * esz * 2..off + k * esz * 2 + esz * 2];
                        let v = read_int(src) >> shift;
                        out[k * esz..k * esz + esz].copy_from_slice(&v.to_le_bytes()[..esz]);
                    }
                }
                0b101001 => {
                    // SSHLL (U=0) / USHLL (U=1)：左移并加宽，shift = immh:immb - esz*8（标准）
                    // q=0 取低 8 lane、q=1 取高 8 lane
                    let shift = imm7 as usize - esz * 8;
                    let d = esz * 2;
                    let se = esz;
                    let off = if q == 1 { 8 } else { 0 };
                    let lanes2 = 8 / esz;
                    for k in 0..lanes2 {
                        let src = &a[k * se + off..k * se + off + se];
                        let v = read_int(src);
                        let v = if u == 0 {
                            let sv = match se {
                                1 => (v as u8) as i8 as i64,
                                2 => (v as u16) as i16 as i64,
                                4 => (v as u32) as i32 as i64,
                                _ => v as i64,
                            };
                            (sv << shift) as u64
                        } else {
                            v << shift
                        };
                        let b = v.to_le_bytes();
                        out[k * d..k * d + d].copy_from_slice(&b[..d]);
                    }
                }
                0b010101 => {
                    // SHL：左移立即数，shift = immh:immb - esz*8
                    let shift = (imm7 as usize).checked_sub(esz * 8).unwrap_or(0);
                    for k in 0..lanes {
                        let v = read_int(&a[k * esz..k * esz + esz]) << shift;
                        let b = v.to_le_bytes();
                        out[k * esz..k * esz + esz].copy_from_slice(&b[..esz]);
                    }
                }
                0b000101 => {
                    // SSRA (U=0) / USRA (U=1)：右移并累加到 Vd（wrapping），shift = esz*16 - immh:immb
                    let shift = (esz * 16).checked_sub(imm7 as usize).unwrap_or(0);
                    let mut d = [0u8; 16];
                    d[..8].copy_from_slice(&self.q[rd as usize][0].to_le_bytes());
                    d[8..].copy_from_slice(&self.q[rd as usize][1].to_le_bytes());
                    for k in 0..lanes {
                        let sh = if u == 0 {
                            let sv = match esz {
                                1 => (a[k] as i8) as i64,
                                2 => (u16::from_le_bytes(a[k * 2..k * 2 + 2].try_into().unwrap()) as i16) as i64,
                                4 => (u32::from_le_bytes(a[k * 4..k * 4 + 4].try_into().unwrap()) as i32) as i64,
                                _ => i64::from_le_bytes(a[k * 8..k * 8 + 8].try_into().unwrap()),
                            };
                            if sv < 0 { sv >> shift } else { (sv as u64 >> shift) as i64 }
                        } else {
                            (rdz(&a[k * esz..k * esz + esz]) >> shift) as i64
                        };
                        let acc = match esz {
                            1 => (d[k] as i8) as i64,
                            2 => (u16::from_le_bytes(d[k * 2..k * 2 + 2].try_into().unwrap()) as i16) as i64,
                            4 => (u32::from_le_bytes(d[k * 4..k * 4 + 4].try_into().unwrap()) as i32) as i64,
                            _ => i64::from_le_bytes(d[k * 8..k * 8 + 8].try_into().unwrap()),
                        };
                        let v = acc.wrapping_add(sh);
                        out[k * esz..k * esz + esz].copy_from_slice(&v.to_le_bytes()[..esz]);
                    }
                }
                0b001001 => {
                    // SRSHR (U=0) / URSHR (U=1)：带舍入的右移：先加 1<<(shift-1)
                    let shift = (esz * 16).checked_sub(imm7 as usize).unwrap_or(0);
                    for k in 0..lanes {
                        let uv = rdz(&a[k * esz..k * esz + esz]);
                        let v = if shift == 0 {
                            uv
                        } else {
                            let half = 1u128 << (shift - 1);
                            if u == 0 {
                                let sv: i128 = match esz {
                                    1 => (uv as u8) as i8 as i128,
                                    2 => (uv as u16) as i16 as i128,
                                    4 => (uv as u32) as i32 as i128,
                                    _ => (uv as i64) as i128,
                                };
                                let s = sv + half as i128;
                                if s < 0 { ((s >> shift) as i64) as u64 } else { ((s >> shift) as u64) }
                            } else {
                                (((uv as u128 + half) >> shift) as u64)
                            }
                        };
                        out[k * esz..k * esz + esz].copy_from_slice(&v.to_le_bytes()[..esz]);
                    }
                }
                0b011101 => {
                    // SQSHL (U=0) / UQSHL (U=1)：饱和移位（左移饱和；负 shift 右移不饱和）
                    let t = imm7 as i64 - esz as i64 * 8;
                    let maxv = match esz { 1 => 0x7Fu64, 2 => 0x7FFF, 4 => 0x7FFF_FFFF, _ => 0x7FFF_FFFF_FFFF_FFFF };
                    let minv = match esz { 1 => 0x80u64, 2 => 0x8000, 4 => 0x8000_0000, _ => 0x8000_0000_0000_0000 };
                    let umax = match esz { 1 => 0xFFu64, 2 => 0xFFFF, 4 => 0xFFFF_FFFF, _ => u64::MAX };
                    for k in 0..lanes {
                        let uv = rdz(&a[k * esz..k * esz + esz]);
                        let v = if u == 1 {
                            if uv == 0 { 0 } else if t >= esz as i64 * 8 { umax } else if t >= 0 {
                                let s = (uv as u128) << t;
                                if s > umax as u128 { umax } else { s as u64 }
                            } else { uv >> (-t) as u32 }
                        } else {
                            let sv = match esz {
                                1 => (uv as u8) as i8 as i64,
                                2 => (uv as u16) as i16 as i64,
                                4 => (uv as u32) as i32 as i64,
                                _ => uv as i64,
                            };
                            if sv == 0 { 0 } else if t >= esz as i64 * 8 { if sv < 0 { minv } else { maxv } }
                            else if t >= 0 {
                                let smin = match esz { 1 => -128i128, 2 => -32768, 4 => -2147483648, _ => -9223372036854775808 };
                                let s = (sv as i128) << t;
                                if s > maxv as i128 { maxv } else if s < smin { minv } else { s as u64 }
                            } else {
                                if sv < 0 { ((sv >> (-t)) as u64) } else { (sv >> (-t)) as u64 }
                            }
                        };
                        out[k * esz..k * esz + esz].copy_from_slice(&v.to_le_bytes()[..esz]);
                    }
                }
                _ => panic!("unimplemented vector shift opcode={} insn={:#x}", opcode, i),
            }
            self.q[rd as usize][0] = u64::from_le_bytes(out[0..8].try_into().unwrap());
            self.q[rd as usize][1] = u64::from_le_bytes(out[8..16].try_into().unwrap());
        }
        // CMEQ #0 / CMLE #0（零立即数变体）：0x0E209800=cmeq v0.8b, v0.8b, #0
        else if i & 0xBFE0_FC00 == 0x0E20_9800 && (i >> 16) & 0x1F == 0 {
            let q = (i >> 30) & 1;
            let sz = (i >> 22) & 3;
            let rn = (i >> 5) & 0x1F;
            let rd = i & 0x1F;
            let u = (i >> 29) & 1; // 0=CMEQ #0（==0），1=CMLE #0（<=0，即无符号全1或带符号<=0）
            let e = 1usize << sz;
            let nb = if q == 1 { 16 } else { 8 };
            let mut a = [0u8; 16];
            a[..8].copy_from_slice(&self.q[rn as usize][0].to_le_bytes());
            a[8..].copy_from_slice(&self.q[rn as usize][1].to_le_bytes());
            let mut out = [0u8; 16];
            for k in 0..nb {
                let lane = &a[k..k + e];
                let hit = if u == 0 {
                    lane.iter().all(|&x| x == 0)
                } else {
                    // CMLE #0：带符号 <= 0
                    let sb = lane[0] & 0x80 != 0;
                    sb || lane.iter().all(|&x| x == 0)
                };
                if hit { for j in 0..e { out[k + j] = 0xFF; } }
            }
            self.q[rd as usize][0] = u64::from_le_bytes(out[0..8].try_into().unwrap());
            self.q[rd as usize][1] = u64::from_le_bytes(out[8..16].try_into().unwrap());
        }
        // FMOV（通用寄存器 ↔ SIMD 标量 64 位）
        else if i & 0xFFE0_FC00 == 0x9E60_0000 && matches!((i >> 16) & 0x3F, 0x26 | 0x27) {
            let rd = i & 0x1F;
            let rn = (i >> 5) & 0x1F;
            if d_to_gp(i) {
                let v = self.q[rn as usize][0];
                self.w(rd, v);
            } else {
                let v = self.r(rn);
                self.q[rd as usize][0] = v;
                self.q[rd as usize][1] = 0;
            }
        }
        // ---- 标量浮点（IEEE 754，编码经 GNU as 生成并按 qemu 对拍校准）----
        // grp bits28-24=11110（三同型/单源/比较/FCSEL/转换），11111（MADD 族）
        // ftype: 0=single 1=double；标量写回按 ARM 规则清零 Q 高位
        else if (i >> 24) & 0x1F >= 0b11110 {
            let ftype = (i >> 22) & 3;
            let rd = i & 0x1F;
            let rn = (i >> 5) & 0x1F;
            let rm = (i >> 16) & 0x1F;
            let bit21 = (i >> 21) & 1;
            let rd_d = self.q[rd as usize];
            let rn_d = self.q[rn as usize];
            let rm_d = self.q[rm as usize];
            let wr_d = |this: &mut Self, rd: u32, v: f64| {
                this.q[rd as usize][0] = v.to_bits();
                this.q[rd as usize][1] = 0;
            };
            let wr_s = |this: &mut Self, rd: u32, v: f32| {
                this.q[rd as usize][0] = v.to_bits() as u64;
                this.q[rd as usize][1] = 0;
            };
            let v_rd = || f64::from_bits(rd_d[0]);
            let v_rn = || f64::from_bits(rn_d[0]);
            let v_rm = || f64::from_bits(rm_d[0]);
            let s_rd = || f32::from_bits(rd_d[0] as u32);
            let s_rn = || f32::from_bits(rn_d[0] as u32);
            let s_rm = || f32::from_bits(rm_d[0] as u32);
            let fmaxp = |a: f64, b: f64| -> f64 {
                if a.is_nan() { a } else if b.is_nan() { b } else { a.max(b) }
            };
            let fminp = |a: f64, b: f64| -> f64 {
                if a.is_nan() { a } else if b.is_nan() { b } else { a.min(b) }
            };
            let rne = |v: f64| -> f64 {
                let f = v.fract();
                if f == 0.0 || v.abs() >= 4503599627370496.0 { return v; }
                if f.abs() == 0.5 {
                    let t = v.trunc();
                    let even = (t / 2.0).fract() == 0.0;
                    if even { t } else { t + f.signum() }
                } else { v.round() }
            };
            if (i >> 24) & 0x1F == 0b11111 {
                // MADD 族：bits28-24=11111，bit21+bit15 选 FMADD/FMSUB/FNMADD/FNMSUB，Ra=bits14-10
                let ra = (i >> 10) & 0x1F;
                let ra_d = self.q[ra as usize];
                let neg = bit21 == 1;
                let sub = (i >> 15) & 1 == 1;
                if ftype == 1 {
                    let (a, b, c) = (v_rn(), v_rm(), f64::from_bits(ra_d[0]));
                    let prod = if neg { -(a * b) } else { a * b };
                    let v = if sub { c - prod } else { c + prod };
                    wr_d(self, rd, v);
                } else {
                    let (a, b, c) = (s_rn(), s_rm(), f32::from_bits(ra_d[0] as u32));
                    let prod = if neg { -(a * b) } else { a * b };
                    let v = if sub { c - prod } else { c + prod };
                    wr_s(self, rd, v);
                }
            }
            // 标量浮点零比较族 FCMGE/FCMGT/FCMLE/FCMLT/FCMEQ（#0 形式）：
            // 归一化 mask 0xFFBF_FC00（清 bit22=size、rn/rd；bit29 保留用于
            // 区分 GE/LE 与 GT/LT/EQ）：
            // FCMGE=0x7EA08800、FCMGT=0x5EA08800、FCMLE=0x7EA09800、
            // FCMLT=0x5EA0A800、FCMEQ=0x5EA0D800（D/S 形由 bit22 区分）。
            // libgcc uw_frame_state_for 用 FCMGE #0 判 eh_frame 基址偏移方向，
            // 未实现会静默跳过导致异常展开 PC 变垃圾 → glibc 汇编 abort。
            else if i & 0xFFBF_FC00 == 0x7EA0_8800 || i & 0xFFBF_FC00 == 0x5EA0_8800
                || i & 0xFFBF_FC00 == 0x7EA0_9800 || i & 0xFFBF_FC00 == 0x5EA0_A800
                || i & 0xFFBF_FC00 == 0x5EA0_D800
            {
                let fpz_mask = i & 0xFFBF_FC00;
                let is_d = (i >> 22) & 1 == 1;
                let vd = if is_d { f64::from_bits(self.q[rn as usize][0]) } else { f32::from_bits(self.q[rn as usize][0] as u32) as f64 };
                let hit = if vd.is_nan() { false }
                    else if fpz_mask == 0x7EA0_8800 { vd >= 0.0 }            // FCMGE
                    else if fpz_mask == 0x5EA0_8800 { vd > 0.0 }             // FCMGT
                    else if fpz_mask == 0x7EA0_9800 { vd <= 0.0 }            // FCMLE
                    else if fpz_mask == 0x5EA0_A800 { vd < 0.0 }             // FCMLT
                    else { vd == 0.0 };                                       // FCMEQ
                let fill = if hit { u64::MAX } else { 0 };
                if is_d {
                    self.q[rd as usize] = [fill, 0];
                } else {
                    self.q[rd as usize] = [fill & 0xFFFF_FFFF, 0];
                }
            } else if (i >> 21) & 1 == 1 && (i >> 10) & 3 == 0b10 {
                // 三同型：bits15-12 选 op（bits11-10=10）
                match (i >> 12) & 0xF {
                    0b0010 => { if ftype == 1 { wr_d(self, rd, v_rn() + v_rm()) } else { wr_s(self, rd, s_rn() + s_rm()) } }         // FADD
                    0b0011 => { if ftype == 1 { wr_d(self, rd, v_rn() - v_rm()) } else { wr_s(self, rd, s_rn() - s_rm()) } }         // FSUB
                    0b0000 => { if ftype == 1 { wr_d(self, rd, v_rn() * v_rm()) } else { wr_s(self, rd, s_rn() * s_rm()) } }         // FMUL
                    0b0001 => { if ftype == 1 { wr_d(self, rd, v_rn() / v_rm()) } else { wr_s(self, rd, s_rn() / s_rm()) } }         // FDIV
                    0b0100 => { if ftype == 1 { wr_d(self, rd, fmaxp(v_rn(), v_rm())) } else { wr_s(self, rd, fmaxp(s_rn() as f64, s_rm() as f64) as f32) } } // FMAX
                    0b0101 => { if ftype == 1 { wr_d(self, rd, fminp(v_rn(), v_rm())) } else { wr_s(self, rd, fminp(s_rn() as f64, s_rm() as f64) as f32) } } // FMIN
                    0b0110 => { let mx = |a: f64, b: f64| if a.is_nan() { b } else if b.is_nan() { a } else { a.max(b) };
                                if ftype == 1 { wr_d(self, rd, mx(v_rn(), v_rm())) } else { wr_s(self, rd, mx(s_rn() as f64, s_rm() as f64) as f32) } }  // FMAXNM
                    0b0111 => { let mn = |a: f64, b: f64| if a.is_nan() { b } else if b.is_nan() { a } else { a.min(b) };
                                if ftype == 1 { wr_d(self, rd, mn(v_rn(), v_rm())) } else { wr_s(self, rd, mn(s_rn() as f64, s_rm() as f64) as f32) } }  // FMINNM
                    0b1000 => { if ftype == 1 { wr_d(self, rd, -(v_rn() * v_rm())) } else { wr_s(self, rd, -(s_rn() * s_rm())) } } // FNMUL
                    0b1101 => {
                        if (i >> 10) & 1 == 1 {
                            // FABD：绝对差（gcc/libm 向量化路径）
                            if ftype == 1 { wr_d(self, rd, (v_rn() - v_rm()).abs()) } else { wr_s(self, rd, (s_rn() - s_rm()).abs()) }
                        } else {
                            // UCVTF/SCVTF (scalar, vector-src)：bit29 选无符号/有符号
                            // 整数位模式在 q[rn] 低 64/32 位 → 浮点（python hashtable_rehash 用）
                            let uu = (i >> 29) & 1;
                            if std::env::var("VELA_IMMDBG").is_ok() { eprintln!("[UCVTFs] rn={} rd={} srcbits={:#x}", rn, rd, self.q[rn as usize][0]); }
                            if ftype == 1 {
                                let v = if uu == 1 { self.q[rn as usize][0] as u64 as f64 } else { self.q[rn as usize][0] as i64 as f64 };
                                wr_d(self, rd, v);
                            } else {
                                let v = if uu == 1 { (self.q[rn as usize][0] as u32) as u64 as f32 } else { (self.q[rn as usize][0] as u32) as i32 as f32 };
                                wr_s(self, rd, v);
                            }
                        }
                    }
                    0b1011 => {
                        // ADDP scalar：q[rn] 低/高两半相加（此表内 0b1011 只此一种，
                        // 编码中 bits20-16 恒为 0b10001=17，勿用 Rm 判断）
                        let v = self.q[rn as usize];
                        if ftype == 1 {
                            wr_d(self, rd, f64::from_bits(v[0]) + f64::from_bits(v[1]));
                        } else {
                            wr_s(self, rd, f32::from_bits(v[0] as u32) + f32::from_bits(v[1] as u32));
                        }
                    }
                    _ => panic!("unimplemented fp three-same op={:#x} insn={:#x}", (i >> 12) & 0xF, i),
                }
            } else if (i >> 10) & 0x3F == 0b001000 {
                // FCMP：Rm=0 且 bit3=1 → #0.0 形式；否则寄存器形式
                let (a, b) = if ftype == 1 {
                    (v_rn(), if (i >> 3) & 1 == 1 { 0.0 } else { v_rm() })
                } else {
                    (s_rn() as f64, if (i >> 3) & 1 == 1 { 0.0 } else { s_rm() as f64 })
                };
                if a.is_nan() || b.is_nan() {
                    self.n = true; self.z = true; self.c = true; self.v = true;
                } else if a < b { self.n = true; self.z = false; self.c = false; self.v = false; }
                else if a == b { self.n = false; self.z = true; self.c = true; self.v = false; }
                else { self.n = false; self.z = false; self.c = true; self.v = false; }
            } else if (i >> 21) & 1 == 1 && (i >> 10) & 3 == 0b11 {
                // FCSEL：cond 在 bits15-12；结果零扩展（S 低 4 字节，H 低 2 字节）
                let cond = (i >> 12) & 0xF;
                let chosen = if self.check_cond(cond) { rn_d } else { rm_d };
                match ftype {
                    1 => self.q[rd as usize] = chosen,
                    0 => self.q[rd as usize] = [chosen[0] & 0xFFFF_FFFF, 0],
                    _ => self.q[rd as usize] = [chosen[0] & 0xFFFF, 0],
                }
            } else if (i >> 21) & 1 == 1 && (i >> 10) & 3 == 0b01 {
                // FCCMP：cond 成立 → NZCV = 比较(Vn, Vm 或 #0.0)；否则 NZCV = cond2(bits3-0)
                let h2f = |b: [u64; 2]| -> f64 {
                    let h = b[0] as u16;
                    let s = ((h >> 15) & 1) as u32;
                    let e = ((h >> 10) & 0x1F) as u32;
                    let m = (h & 0x3FF) as u32;
                    let bits = if e == 0 {
                        if m == 0 { s << 31 } else {
                            let mut ee = 113u32; let mut mm = m;
                            while mm & 0x400 == 0 { mm <<= 1; ee -= 1; }
                            mm &= 0x3FF; (s << 31) | (ee << 23) | mm
                        }
                    } else if e == 31 {
                        (s << 31) | (0xFF << 23) | (if m != 0 { 0x200_000 | (m << 13) } else { 0 })
                    } else {
                        (s << 31) | ((e + 127 - 15) << 23) | (m << 13)
                    };
                    f32::from_bits(bits) as f64
                };
                let (a, b) = if ftype == 1 {
                    (v_rn(), if rm == 31 { 0.0 } else { v_rm() })
                } else if ftype == 2 {
                    (h2f(self.q[rn as usize]), if rm == 31 { 0.0 } else { h2f(self.q[rm as usize]) })
                } else {
                    (s_rn() as f64, if rm == 31 { 0.0 } else { s_rm() as f64 })
                };
                if self.check_cond((i >> 12) & 0xF) {
                    if a.is_nan() || b.is_nan() {
                        self.n = true; self.z = true; self.c = true; self.v = true;
                    } else if a < b { self.n = true; self.z = false; self.c = false; self.v = false; }
                    else if a == b { self.n = false; self.z = true; self.c = true; self.v = false; }
                    else { self.n = false; self.z = false; self.c = true; self.v = false; }
                } else {
                    let nzcv = (i & 0xF) as u8;
                    self.n = nzcv & 8 != 0; self.z = nzcv & 4 != 0; self.c = nzcv & 2 != 0; self.v = nzcv & 1 != 0;
                }
            } else if (i >> 10) & 0x3F == 0b000000 {
                // 转换族：Rm 选 op；sf=bit31（int→fp 的源宽 / fp→int 的目标宽）
                let sf = i >> 31 & 1;
                match rm {
                    2 => { // SCVTF
                        if ftype == 1 {
                            let src = if sf == 1 { self.r(rn) as i64 as f64 } else { self.r32(rn) as i32 as f64 };
                            wr_d(self, rd, src);
                        } else {
                            let src = if sf == 1 { self.r(rn) as i64 as f32 } else { self.r32(rn) as i32 as f32 };
                            wr_s(self, rd, src);
                        }
                    }
                    3 => { // UCVTF
                        if ftype == 1 {
                            let src = if sf == 1 { self.r(rn) as u64 as f64 } else { self.r32(rn) as u32 as f64 };
                            wr_d(self, rd, src);
                        } else {
                            let src = if sf == 1 { self.r(rn) as u64 as f32 } else { self.r32(rn) as u32 as f32 };
                            wr_s(self, rd, src);
                        }
                    }
                    0x1E => { // FCVTAS（就近远离零舍入转整数，glibc printf/strtod 用）——源是 Rn（FP 寄存器）！
                        if ftype == 1 {
                            if sf == 1 { self.w(rd, v_rn() as i64 as u64) } else { self.w32(rd, v_rn() as i32 as u32) }
                        } else {
                            if sf == 1 { self.w(rd, s_rn() as i64 as u64) } else { self.w32(rd, s_rn() as i32 as u32) }
                        }
                    }
                    0x1F => { // FCVTAU
                        if ftype == 1 {
                            if sf == 1 { self.w(rd, v_rn().to_bits()) } else { self.w32(rd, v_rn().to_bits() as u32) }
                        } else {
                            if sf == 1 { self.w(rd, s_rn() as u64) } else { self.w32(rd, s_rn() as u64 as u32) }
                        }
                    }
                    0x0F => { // FCVTZS 定点变体（rmode=11, bits17-16=11, bits15-10=scale）—— glibc strtod/printf 用
                        let scale = ((i >> 10) & 0x3F) as u32;
                        let (m, is_d) = if ftype == 1 { (v_rn(), true) } else { (s_rn() as f64, false) };
                        let scaled = if scale > 0 { m / (1u64 << scale) as f64 } else { m };
                        let v = scaled as i64 as u64;
                        if is_d { if sf == 1 { self.w(rd, v) } else { self.w32(rd, v as i32 as u32) } }
                        else { if sf == 1 { self.w(rd, v) } else { self.w32(rd, v as i32 as u32) } }
                    }
                    0x18 => { // FCVTZS（默认 RNE，饱和）——源是 Rn！
                        if ftype == 1 {
                            if sf == 1 { self.w(rd, v_rn() as i64 as u64) } else { self.w32(rd, v_rn() as i32 as u32) }
                        } else {
                            if sf == 1 { self.w(rd, s_rn() as i64 as u64) } else { self.w32(rd, s_rn() as i32 as u32) }
                        }
                    }
                    0x19 => { // FCVTZU —— 源是 Rn！
                        if ftype == 1 {
                            if sf == 1 { self.w(rd, v_rn() as u64) } else { self.w32(rd, v_rn() as u64 as u32) }
                        } else {
                            if sf == 1 { self.w(rd, s_rn() as u64) } else { self.w32(rd, s_rn() as u64 as u32) }
                        }
                    }
                    6 => { // FMOV fp→gp
                        if ftype == 1 { self.w(rd, rn_d[0]) } else { self.w32(rd, rn_d[0] as u32) }
                    }
                    7 => { // FMOV gp→fp
                        if ftype == 1 {
                            self.q[rd as usize][0] = self.r(rn); self.q[rd as usize][1] = 0;
                        } else {
                            self.q[rd as usize][0] = (self.r32(rn) as u64); self.q[rd as usize][1] = 0;
                        }
                    }
                    14 => { // FCVTZS 定点变体（bit21=1, scale=bits10-15）
                        let scale = ((i >> 10) & 0x3F) as u32;
                        let m = if ftype == 1 { v_rn() } else { s_rn() as f64 };
                        let v = (m * (1u64 << scale) as f64).floor() as i64 as u64;
                        if sf == 1 { self.w(rd, v) } else { self.w32(rd, v as i32 as u32) }
                    }
                    30 => { // FCVTZU 定点变体
                        let scale = ((i >> 10) & 0x3F) as u32;
                        let m = if ftype == 1 { v_rn() } else { s_rn() as f64 };
                        let v = (m * (1u64 << scale) as f64).floor().max(0.0) as u64;
                        if sf == 1 { self.w(rd, v) } else { self.w32(rd, v as u32) }
                    }
                    0 => { // SCVTF 定点（int×2^-scale→fp）
                        let scale = ((i >> 10) & 0x3F) as u32;
                        let src = if sf == 1 { self.r(rn) as i64 as f64 } else { self.r32(rn) as i32 as f64 };
                        let v = src / (1u64 << scale) as f64;
                        if ftype == 1 { wr_d(self, rd, v) } else { wr_s(self, rd, v as f32) }
                    }
                    1 => { // UCVTF 定点
                        let scale = ((i >> 10) & 0x3F) as u32;
                        let src = if sf == 1 { self.r(rn) as u64 as f64 } else { self.r32(rn) as u32 as f64 };
                        let v = src / (1u64 << scale) as f64;
                        if ftype == 1 { wr_d(self, rd, v) } else { wr_s(self, rd, v as f32) }
                    }
                    4 => { // FJCVTZS（v8.3 JS 转换，qemu 实测对拍）
                        let m = if ftype == 1 { v_rn() } else { s_rn() as f64 };
                        let (mut result, mut overflow, mut inexact) = if m.is_nan() {
                            (0x8000_0000u64, true, false)
                        } else {
                            // FE_TOWARDZERO 截断到 [-2^31, 2^31)
                            let truncated = m.trunc();
                            let ovf = !(truncated >= -2147483648.0 && truncated <= 2147483647.0);
                            let r = if ovf { 0x8000_0000u64 } else { ((truncated as i32) as u32) as u64 };
                            (r, ovf, truncated != m)
                        };
                        let _ = &mut result;
                        self.w32(rd, result as u32);
                        self.n = (result >> 31) & 1 == 1;
                        self.z = result & 0xFFFF_FFFF == 0;
                        self.c = inexact;
                        self.v = overflow;
                    }
                    _ => panic!("unimplemented fp convert rm={} insn={:#x}", rm, i),
                }
            } else if bit21 == 1 && (i >> 10) & 3 == 0b00 {
                if (i >> 12) & 1 == 1 && (i >> 5) & 0x7F == 0 {
                    // FMOV（立即数）：bit12=1、bits11-5=0，imm8=bits20-13
                    // v = (-1)^a × 2^(NOT(b):c:d - 3) × (16+efgh)/16
                    let imm8 = (i >> 13) & 0xFF;
                    let a = imm8 >> 7 & 1;
                    let b = imm8 >> 6 & 1;
                    let c = imm8 >> 5 & 1;
                    let d = imm8 >> 4 & 1;
                    let efgh = imm8 & 0xF;
                    let exp = (((!b) & 1) << 2 | c << 1 | d) as i32 - 3;
                    let v = (1.0 + efgh as f64 / 16.0) * 2f64.powi(exp);
                    let v = if a == 1 { -v } else { v };
                    if ftype == 1 { wr_d(self, rd, v) } else { wr_s(self, rd, v as f32) }
                } else if (i >> 12) & 0xF != 0 {
                // 单源：bits15-12 组，Rm 选 op
                match (i >> 12) & 0xF {
                    0b0100 => { match rm {
                        0 => { if ftype == 1 { self.q[rd as usize] = rn_d } else { wr_s(self, rd, s_rn()) } } // FMOV
                        1 => { if ftype == 1 { wr_d(self, rd, -v_rn()) } else { wr_s(self, rd, -s_rn()) } }   // FNEG
                        2 => { // FCVT 到更窄（d→s，RNE）
                            if ftype == 1 { wr_s(self, rd, v_rn() as f32) }
                            else { panic!("fcvt s->h unsupported") }
                        }
                        5 => { if ftype == 1 { wr_d(self, rd, v_rn().floor()) } else { wr_s(self, rd, s_rn().floor()) } }   // FRINTM
                        6 => { if ftype == 1 { wr_d(self, rd, v_rn().round()) } else { wr_s(self, rd, s_rn().round()) } }   // FRINTA
                        7 => { if ftype == 1 { wr_d(self, rd, rne(v_rn())) } else { wr_s(self, rd, rne(s_rn() as f64) as f32) } } // FRINTI
                        3 => { if ftype == 1 { wr_d(self, rd, v_rn().trunc()) } else { wr_s(self, rd, s_rn().trunc()) } }   // FRINTZ
                        4 => { if ftype == 1 { wr_d(self, rd, v_rn().ceil()) } else { wr_s(self, rd, s_rn().ceil()) } }     // FRINTP
                        8 => { if ftype == 1 { wr_d(self, rd, rne(v_rn())) } else { wr_s(self, rd, rne(s_rn() as f64) as f32) } } // FRINTN
                        _ => panic!("unimplemented fp single-src grp4 rm={} insn={:#x}", rm, i),
                        } }
                    0b1100 => match rm {
                        0 => { if ftype == 1 { wr_d(self, rd, v_rn().abs()) } else { wr_s(self, rd, s_rn().abs()) } } // FABS
                        1 => { if ftype == 1 { wr_d(self, rd, v_rn().sqrt()) } else { wr_s(self, rd, s_rn().sqrt()) } } // FSQRT
                        2 => { // FCVT 到更宽（s→d 精确）
                            if ftype == 0 { wr_d(self, rd, s_rn() as f64) }
                            else { panic!("fcvt d->h unsupported") }
                        }
                        _ => panic!("unimplemented fp single-src grpC rm={} insn={:#x}", rm, i),
                    },
                    _ => panic!("unimplemented fp single-src op={:#x} insn={:#x}", (i >> 12) & 0xF, i),
                }
                }
            } else {
                panic!("unimplemented fp group insn={:#x} pc={:#x}", i, pc);
            }
        }
        // ADDP（整数成对加）：out[k] = concat(vN,vM)[2k] + [2k+1]
        // 编码：grp=0x2E/0x4E 族，bit21=0，bits15-10=101110（与 EXT 的 bits23-21=000 不冲突：ADDP bit22=1）
        else if (i >> 24) & 0x3F == 0b001110
            && (i >> 10) & 0x3F == 0b101111
            && i & 0x8000_0000 == 0
        {
            let q = (i >> 30) & 1;
            let sz = (i >> 22) & 3;
            let rn = (i >> 5) & 0x1F;
            let rm = (i >> 16) & 0x1F;
            let rd = i & 0x1F;
            let e = 1usize << sz;
            let n = if q == 1 { 16 } else { 8 };
            let mut seq = [0u8; 32];
            seq[..8].copy_from_slice(&self.q[rn as usize][0].to_le_bytes());
            seq[8..16].copy_from_slice(&self.q[rn as usize][1].to_le_bytes());
            seq[16..24].copy_from_slice(&self.q[rm as usize][0].to_le_bytes());
            seq[24..].copy_from_slice(&self.q[rm as usize][1].to_le_bytes());
            let mut out = [0u8; 16];
            let lanes = n / e;
            for k in 0..lanes {
                let a = &seq[2 * k * e..2 * k * e + e];
                let b = &seq[2 * k * e + e..2 * k * e + 2 * e];
                let s = read_int(a).wrapping_add(read_int(b));
                out[k * e..k * e + e].copy_from_slice(&s.to_le_bytes()[..e]);
            }
            self.q[rd as usize][0] = u64::from_le_bytes(out[0..8].try_into().unwrap());
            self.q[rd as usize][1] = u64::from_le_bytes(out[8..16].try_into().unwrap());
        }
        // UMAXP / UMINP（成对无符号 max/min）
        else if i & 0xBF20_FC00 == 0x2E20_A400 || i & 0xBF20_FC00 == 0x2E20_AC00 {
            let q = (i >> 30) & 1;
            let size = (i >> 22) & 3;
            let rn = (i >> 5) & 0x1F;
            let rm = (i >> 16) & 0x1F;
            let rd = i & 0x1F;
            let min = i & 0x0000_0800 != 0; // 汇编器实测: umaxp=0x6e23a464, uminp=0x6e23ac64 → bit11=1 为 MINP
            let e = 1usize << size;
            let signed = (i >> 29) & 1 == 0; // smaxp/sminp U=0
            let mut av = [0u8; 16];
            av[..8].copy_from_slice(&self.q[rn as usize][0].to_le_bytes());
            av[8..].copy_from_slice(&self.q[rn as usize][1].to_le_bytes());
            // 成对语义：元素序列 = [Vn 逐 lane][Vm 逐 lane]，pair i = (e[2i], e[2i+1])
            let mut seq = [0u8; 32];
            let n = if q == 1 { 16 } else { 8 };
            seq[..n].copy_from_slice(&av[..n]);
            let mut bv = [0u8; 16];
            bv[..8].copy_from_slice(&self.q[rm as usize][0].to_le_bytes());
            bv[8..].copy_from_slice(&self.q[rm as usize][1].to_le_bytes());
            seq[n..2 * n].copy_from_slice(&bv[..n]);
            let mut out = [0u8; 16];
            let lanes = n / e;
            let val = |b: &[u8]| -> i128 {
                let v = read_int(&b[..e]);
                if signed {
                    match e {
                        1 => (v as u8) as i8 as i128,
                        2 => (v as u16) as i16 as i128,
                        4 => (v as u32) as i32 as i128,
                        _ => v as i128,
                    }
                } else {
                    v as i128
                }
            };
            for k in 0..lanes {
                let ai = 2 * k * e;
                let bi = 2 * k * e + e;
                let (av, bv) = (val(&seq[ai..]), val(&seq[bi..]));
                let pick_a = if min { av <= bv } else { av >= bv };
                let w = if pick_a { &seq[ai..ai + e] } else { &seq[bi..bi + e] };
                out[k * e..k * e + e].copy_from_slice(w);
            }
            self.q[rd as usize][0] = u64::from_le_bytes(out[0..8].try_into().unwrap());
            self.q[rd as usize][1] = u64::from_le_bytes(out[8..16].try_into().unwrap());
        }
        // CMEQ #0 / CMLE #0（零立即数变体）：0x0E209800=cmeq v0.8b, v0.8b, #0
        else if i & 0xBFE0_FC00 == 0x0E20_9800 && (i >> 16) & 0x1F == 0 {
            let q = (i >> 30) & 1;
            let sz = (i >> 22) & 3;
            let rn = (i >> 5) & 0x1F;
            let rd = i & 0x1F;
            let u = (i >> 29) & 1; // 0=CMEQ #0（==0），1=CMLE #0（<=0，即无符号全1或带符号<=0）
            let e = 1usize << sz;
            let nb = if q == 1 { 16 } else { 8 };
            let mut a = [0u8; 16];
            a[..8].copy_from_slice(&self.q[rn as usize][0].to_le_bytes());
            a[8..].copy_from_slice(&self.q[rn as usize][1].to_le_bytes());
            let mut out = [0u8; 16];
            for k in 0..nb {
                let lane = &a[k..k + e];
                let hit = if u == 0 {
                    lane.iter().all(|&x| x == 0)
                } else {
                    // CMLE #0：带符号 <= 0
                    let sb = lane[0] & 0x80 != 0;
                    sb || lane.iter().all(|&x| x == 0)
                };
                if hit { for j in 0..e { out[k + j] = 0xFF; } }
            }
            self.q[rd as usize][0] = u64::from_le_bytes(out[0..8].try_into().unwrap());
            self.q[rd as usize][1] = u64::from_le_bytes(out[8..16].try_into().unwrap());
        }
        // AdvSIMD 三寄存器向量通用组：bits28-24=01110（EXT、向量移位立即数等
        // 已在前面的分支处理；TBL/TBX 落到 default panic）
        // by-element 拓宽乘法（d 形式）：UMLAL/SMLAL/UMLSL/SMLSL{2} Vd.2D, Vn.{2S|4S}, Vm.S[idx]
        else if (i >> 24) & 0x1F == 0x0F && (i >> 26) & 1 == 1 && (i >> 10) & 1 == 0
            && matches!((i >> 12) & 0xF, 0x2 | 0x6) {
            let q = ((i >> 30) & 1) as usize; // bit30 = "2" 形式（高半源）
            let u = (i >> 29) & 1;
            let sub = (i >> 14) & 1 == 1; // bit14: 0=LAL 1=LSL
            let idx = (((i >> 11) & 1) << 1 | (i >> 21) & 1) as usize;
            let rn = (i >> 5) & 0x1F;
            let rm = (i >> 16) & 0x1F;
            let rd = i & 0x1F;
            let mut va = [0u8; 16];
            let mut vb = [0u8; 16];
            for (j, w) in self.q[rn as usize].iter().enumerate() {
                va[j * 8..j * 8 + 8].copy_from_slice(&w.to_le_bytes());
            }
            for (j, w) in self.q[rm as usize].iter().enumerate() {
                vb[j * 8..j * 8 + 8].copy_from_slice(&w.to_le_bytes());
            }
            for k in 0..2usize {
                let off = q * 8 + k * 4;
                let a = u32::from_le_bytes(va[off..off + 4].try_into().unwrap());
                let b = u32::from_le_bytes(vb[idx * 4..idx * 4 + 4].try_into().unwrap());
                let p: i64 = if u == 1 {
                    (a as u64 as i64).wrapping_mul(b as u64 as i64)
                } else {
                    (a as i32 as i64).wrapping_mul(b as i32 as i64)
                };
                let acc = self.q[rd as usize][k];
                let v = if sub { acc.wrapping_sub(p as u64) } else { acc.wrapping_add(p as u64) };
                self.q[rd as usize][k] = v;
            }
        }
        // MOPS（Armv8.7 memcpy/memset）：类 011001、bit10=1；CPY=bits23-22∈{00,01,10}，SET=11。
        // 字段：dst=bits[4:0]，src/值=bits[20:16]，长度=bits[9:5]
        else if (i >> 24) & 0x3F == 0b011001 && (i >> 10) & 1 == 1 {
            let rd = i & 0x1F;          // 目标地址
            let rs = (i >> 16) & 0x1F;  // 源地址（cpy）/ 值（set）
            let rm = (i >> 5) & 0x1F;   // 长度
            if (i >> 22) & 3 == 0b11 {
                // SET 家族（bits23-22=11，option=bits19-18，10=SETE 反向）：
                // 规范写回：Xd 推进/后退 n，Xn 不变，Xm 清零
                let n = self.r(rm) as usize;
                let d0 = self.r(rd);
                let pat = self.r(rs).to_le_bytes();
                let backward = (i >> 18) & 3 == 0b10;
                if backward {
                    let mut off = n;
                    while off > 0 {
                        let c = off.min(8);
                        let base = off - c;
                        mem.write(d0 + base as u64, &pat[..c]);
                        off -= c;
                    }
                    self.set_r_or_sp(rd, d0.wrapping_sub(n as u64));
                } else {
                    let mut off = 0usize;
                    while off < n {
                        let c = (n - off).min(8);
                        mem.write(d0 + off as u64, &pat[..c]);
                        off += c;
                    }
                    self.set_r_or_sp(rd, d0.wrapping_add(n as u64));
                }
                self.set_r_or_sp(rm, 0);
            } else if (i >> 19) & 1 == 1 {
                // CPY 家族（bit19=1，option=bits23-22，10=CPYFE 反向）：
                // 先整块读后整块写 = memmove 语义（重叠安全）；写回随方向 ±n，Xm 清零
                let n = self.r(rm) as usize;
                let d0 = self.r(rd); let s0 = self.r(rs);
                let backward = (i >> 22) & 3 == 0b10;
                let mut buf = vec![0u8; n];
                if n > 0 { mem.read(s0, &mut buf); mem.write(d0, &buf); }
                if backward {
                    self.set_r_or_sp(rd, d0.wrapping_sub(n as u64));
                    self.set_r_or_sp(rs, s0.wrapping_sub(n as u64));
                } else {
                    self.set_r_or_sp(rd, d0.wrapping_add(n as u64));
                    self.set_r_or_sp(rs, s0.wrapping_add(n as u64));
                }
                self.set_r_or_sp(rm, 0);
            }
            // bit19=0 且非 SET：编码空洞，忽略（不 panic，避免误伤未归档 MOPS 变体）
        }
        // stlur/ldlur（RCpc2 LDAPUR/STLUR 全宽度）：类 011001、bit10=0 区别于 MOPS（bit10=1）
        else if (i >> 24) & 0x3F == 0b011001 && (i >> 10) & 1 == 0 {
            let store = (i >> 22) & 1 == 0;
            let size = match (i >> 30) & 3 { 0 => 1usize, 1 => 2, 2 => 4, _ => 8 };
            let imm = ((i >> 12) & 0x1FF) as u64;
            let imm = if imm & 0x100 != 0 { imm | !0x1FF } else { imm }; // 符号扩展 9 位
            let rn = (i >> 5) & 0x1F;
            let rt = i & 0x1F;
            let addr = if rn == 31 { self.sp } else { self.x[rn as usize] }.wrapping_add(imm);
            if store {
                let v = self.x[rt as usize];
                let b = v.to_le_bytes()[..size].to_vec();
                mem.write(addr, &b);
                if std::env::var("VELA_WMEM").is_ok() { std::eprintln!("[XW] pc={:#x} addr={:#x}", pc, if false {0} else {addr}); }
            } else {
                let mut b = vec![0u8; size];
                mem.read(addr, &mut b);
                b.resize(8, 0);
                self.x[rt as usize] = u64::from_le_bytes(b.try_into().unwrap());
            }
        }
        // XAR（SHA3）：Vd.2D[k] = ror64(Vn[k] ^ Vm[k], imm6)；bit23=1、bits22-21=00、bits31-30=11
        else if (i >> 24) & 0x3F == 0b001110 && (i >> 23) & 1 == 1 && (i >> 21) & 3 == 0 && (i >> 30) & 3 == 0b11 {
            let imm = ((i >> 10) & 0x3F) as u32;
            let rn = (i >> 5) & 0x1F;
            let rm = (i >> 16) & 0x1F;
            let rd = i & 0x1F;
            for k in 0..2 {
                let x = self.q[rn as usize][k] ^ self.q[rm as usize][k];
                self.q[rd as usize][k] = x.rotate_right(imm);
            }
        }
        else if (i >> 24) & 0x1F == 0x0E {
            let q = (i >> 30) & 1;
            let u = (i >> 29) & 1;
            let size = (i >> 22) & 3;
            let opcode = (i >> 10) & 0x3F;
            let rn = (i >> 5) & 0x1F;
            let rd = i & 0x1F;
            let n = if q == 1 { 16 } else { 8 };
            let esz = 1usize << size;
            let mut va = [0u8; 16];
            va[..8].copy_from_slice(&self.q[rn as usize][0].to_le_bytes());
            va[8..].copy_from_slice(&self.q[rn as usize][1].to_le_bytes());
            let rm = (i >> 16) & 0x1F;
            let mut vb = [0u8; 16];
            vb[..8].copy_from_slice(&self.q[rm as usize][0].to_le_bytes());
            vb[8..].copy_from_slice(&self.q[rm as usize][1].to_le_bytes());
            let mut out = [0u8; 16];
            let lanes = n / esz;
            let sgn_v = |b: &[u8], e: usize| -> i64 {
                let v = read_int(&b[..e]);
                match e { 1 => (v as u8) as i8 as i64, 2 => (v as u16) as i16 as i64, 4 => (v as u32) as i32 as i64, _ => v as i64 }
            };
            let ugn_v = |b: &[u8], e: usize| -> u64 { read_int(&b[..e]) };
            match opcode {
                0b001000 => {
                    // SSUBL/USUBL（3-reg-same，U=0/1）：加宽减；esz=窄 lane 宽，结果 2esz；q=1（SSUBL2）窄源取高 8 字节
                    let d = esz * 2;
                    let off = if q == 1 { 8 } else { 0 };
                    let ld = 8 / esz;
                    for k in 0..ld {
                        let a = if u == 1 { ugn_v(&va[off + k * esz..], esz) as i64 } else { sgn_v(&va[off + k * esz..], esz) };
                        let b = if u == 1 { ugn_v(&vb[off + k * esz..], esz) as i64 } else { sgn_v(&vb[off + k * esz..], esz) };
                        let s = (a - b) as u64;
                        out[k * d..k * d + d].copy_from_slice(&s.to_le_bytes()[..d]);
                    }
                }
                0b001001 => {
                    // SQSUB/UQSUB：饱和减
                    let smin = match esz { 1 => -128i64, 2 => -32768, 4 => -2147483648, _ => -9223372036854775808 };
                    let smax = match esz { 1 => 127i64, 2 => 32767, 4 => 2147483647, _ => 9223372036854775807 };
                    let umax = match esz { 1 => 0xFFu64, 2 => 0xFFFF, 4 => 0xFFFF_FFFF, _ => u64::MAX };
                    for k in 0..lanes {
                        let av = &va[k * esz..k * esz + esz];
                        let bv = &vb[k * esz..k * esz + esz];
                        let v: u64 = if u == 1 {
                            let s = ugn_v(av, esz).saturating_sub(ugn_v(bv, esz));
                            if s > umax { umax } else { s }
                        } else {
                            let s = sgn_v(av, esz).saturating_sub(sgn_v(bv, esz));
                            if s > smax { smax as u64 } else if s < smin { smin as u64 } else { s as u64 }
                        };
                        out[k * esz..k * esz + esz].copy_from_slice(&v.to_le_bytes()[..esz]);
                    }
                }
                0b001010 => {
                    // SQXTN/UQXTN：饱和窄化（源 esize = 2×dest esize），Q=1 写满 16B，Q=0 只写低半
                    let src_e = esz * 2;
                    let smin = match esz { 1 => -128i64, 2 => -32768, 4 => -2147483648, _ => -9223372036854775808 };
                    let smax = match esz { 1 => 127i64, 2 => 32767, 4 => 2147483647, _ => 9223372036854775807 };
                    let umax = match esz { 1 => 0xFFu64, 2 => 0xFFFF, 4 => 0xFFFF_FFFF, _ => u64::MAX };
                    let lanes_out = 16 / esz;
                    let k_end = if q == 1 { lanes_out } else { lanes_out / 2 };
                    for k in 0..k_end {
                        let av = &va[k * src_e..k * src_e + src_e];
                        let v: u64 = if u == 1 {
                            let a = ugn_v(av, src_e);
                            if a > umax { umax } else { a }
                        } else {
                            let a = sgn_v(av, src_e) as i64;
                            if a > smax { smax as u64 } else if a < smin { smin as u64 } else { a as u64 }
                        };
                        out[k * esz..k * esz + esz].copy_from_slice(&v.to_le_bytes()[..esz]);
                    }
                    if q == 0 {
                        for j in 8..16 { out[j] = 0; }
                    }
                }
                0b000000 | 0b000100 => {
                    // SADDL/SUBL (000000, 窄×窄加宽；U=1 时 SUBL 为减) / SADDW/SUBW (000100, Vn 宽+Vm 窄)
                    // q=1（*2 变体）：两个窄源取高 8 字节；W 系列的 Vn 是全 128 位宽向量不取半
                    let d = esz * 2;
                    let off = if q == 1 { 8 } else { 0 };
                    let ld = 8 / esz;
                    let is_sub = opcode == 0b000000 && u == 1;
                    for k in 0..ld {
                        let (ai, bi) = if opcode == 0b000000 {
                            (off + k * esz, off + k * esz)
                        } else {
                            (k * d, off + k * esz)
                        };
                        // ADDW 的 Vn 是宽 lane（d 字节）；SADDL 的 Vn 是窄 lane（esz 字节）
                        let (ra, rb) = if opcode == 0b000100 { (d, esz) } else { (esz, esz) };
                        let a = if u == 1 { ugn_v(&va[ai..], ra) as i64 } else { sgn_v(&va[ai..], ra) };
                        let b = if u == 1 { ugn_v(&vb[bi..], rb) as i64 } else { sgn_v(&vb[bi..], rb) };
                        let s = if is_sub { (a - b) as u64 } else { (a + b) as u64 };
                        out[k * d..k * d + d].copy_from_slice(&s.to_le_bytes()[..d]);
                    }
                }
                0b000001 | 0b000101 => {
                    // UHADD/SHADD (000001)、URHADD/SRHADD (000101)：平均
                    let rnd = opcode == 0b000101;
                    for k in 0..lanes {
                        let av = &va[k * esz..k * esz + esz];
                        let bv = &vb[k * esz..k * esz + esz];
                        let v: u64 = if u == 1 {
                            (ugn_v(av, esz) + ugn_v(bv, esz) + if rnd { 1 } else { 0 }) >> 1
                        } else {
                            ((sgn_v(av, esz) + sgn_v(bv, esz) + if rnd { 1 } else { 0 }) >> 1) as u64
                        };
                        out[k * esz..k * esz + esz].copy_from_slice(&v.to_le_bytes()[..esz]);
                    }
                }
                0b000110 | 0b010110 => {
                    // UZP1/UZP2（Q=1 时源索引跨两个寄存器拼接）
                    // rm==0 → 2 寄存器形式：REV16（000110, U=0）/ MVN（010110, U=1），qemu 实测
                    if rm == 0 {
                        if opcode == 0b000110 {
                            // REV16：每个 2 字节 lane 内两字节互换
                            for k in 0..8 {
                                out[2 * k] = va[2 * k + 1];
                                out[2 * k + 1] = va[2 * k];
                            }
                        } else {
                            // MVN：按位取反
                            for k in 0..16 {
                                out[k] = !va[k];
                            }
                        }
                    } else {
                    let off = if opcode == 0b000110 { 0 } else { 1 };
                    for k in 0..lanes {
                        let j = 2 * k + off;
                        let src = if j < lanes { &va } else { &vb };
                        let jj = j % lanes;
                        out[k * esz..k * esz + esz].copy_from_slice(&src[jj * esz..jj * esz + esz]);
                    }
                    }
                }
                0b001110 => {
                    // ZIP1
                    let h = lanes / 2;
                    for k in 0..h {
                        out[2 * k * esz..2 * k * esz + esz].copy_from_slice(&va[k * esz..k * esz + esz]);
                        out[(2 * k + 1) * esz..(2 * k + 1) * esz + esz].copy_from_slice(&vb[k * esz..k * esz + esz]);
                    }
                }
                0b011110 => {
                    // ZIP2；rm==1 → FCVTL（U=0）：f16 对展开为 f32，qemu 实测
                    if rm == 1 {
                        for k in 0..n / 4 {
                            let h = u16::from_le_bytes(va[2 * k..2 * k + 2].try_into().unwrap());
                            let sign = if h >> 15 == 1 { -1.0f64 } else { 1.0f64 };
                            let exp = ((h >> 10) & 0x1F) as i32;
                            let frac = (h & 0x3FF) as f64;
                            let v = if exp == 0 {
                                sign * frac * (2f64).powi(-24)
                            } else if exp == 31 {
                                if frac == 0.0 { sign * f64::INFINITY } else { sign * f64::NAN }
                            } else {
                                sign * (1.0 + frac / 1024.0) * (2f64).powi(exp - 15)
                            };
                            out[k * 4..k * 4 + 4].copy_from_slice(&(v as f32).to_le_bytes());
                        }
                    } else {
                    let h = lanes / 2;
                    for k in 0..h {
                        out[2 * k * esz..2 * k * esz + esz].copy_from_slice(&va[(k + h) * esz..(k + h) * esz + esz]);
                        out[(2 * k + 1) * esz..(2 * k + 1) * esz + esz].copy_from_slice(&vb[(k + h) * esz..(k + h) * esz + esz]);
                    }
                    }
                }
                0b000010 => {
                    // rm==0：REV64（U=0，8 字节块内 4 字节字反序）/ REV32（U=1，4 字节块内 2 字节字反序），qemu 实测
                    if u == 0 {
                        for k in 0..2 {
                            for j in 0..4 {
                                out[k * 8 + 4 + j] = va[k * 8 + j];
                                out[k * 8 + j] = va[k * 8 + 4 + j];
                            }
                        }
                    } else {
                        for k in 0..4 {
                            for j in 0..2 {
                                out[k * 4 + 2 + j] = va[k * 4 + j];
                                out[k * 4 + j] = va[k * 4 + 2 + j];
                            }
                        }
                    }
                }
                0b001010 => {
                    // rm==0 → SADDLP（U=0）/ UADDLP（U=1）：成对相加加宽，qemu 实测
                    if rm == 0 {
                        let d = esz * 2;
                        for k in 0..lanes / 2 {
                            let a = if u == 1 { ugn_v(&va[2 * k * esz..], esz) } else { sgn_v(&va[2 * k * esz..], esz) as u64 };
                            let b = if u == 1 { ugn_v(&va[(2 * k + 1) * esz..], esz) } else { sgn_v(&va[(2 * k + 1) * esz..], esz) as u64 };
                            let s = (a as i128 + b as i128) as u64;
                            out[k * d..k * d + d].copy_from_slice(&s.to_le_bytes()[..d]);
                        }
                    } else {
                    // rm==1 → XTN（U=0）：窄化取低半；qemu 实测 XTN.2s = 0x0ea12800：
                    // out.s[k] = va 每 esz*2 字节宽 lane 的低 esz 字节，Q=0 时输出只占低 n 字节、高 n 字节清零
                    let dl = (16 / (esz * 2)).min(lanes); // 源宽 lane 数（16B 内）
                    for k in 0..dl {
                        out[k * esz..k * esz + esz].copy_from_slice(&va[k * esz * 2..k * esz * 2 + esz]);
                    }
                    }
                }
                0b011010 => {
                    // TRN2；rm==1 → FCVTN（U=0）：f64 对折为 f32，qemu 实测
                    if rm == 1 {
                        for k in 0..n / 8 {
                            let v = f64::from_le_bytes(va[k * 8..k * 8 + 8].try_into().unwrap());
                            out[k * 4..k * 4 + 4].copy_from_slice(&(v as f32).to_le_bytes());
                        }
                    } else {
                    for k in 0..lanes / 2 {
                        out[2 * k * esz..2 * k * esz + esz].copy_from_slice(&va[(2 * k + 1) * esz..(2 * k + 1) * esz + esz]);
                        out[(2 * k + 1) * esz..(2 * k + 1) * esz + esz].copy_from_slice(&vb[(2 * k + 1) * esz..(2 * k + 1) * esz + esz]);
                    }
                    }
                }
                0b010000 | 0b011000 => {
                    // ADDHN/RADDHN (010000)、SUBHN (011000)：宽 lane 相加后 >> esz*8 取窄高位
                    // esz=窄结果宽；源为宽 lane（esz*2 字节），q=0 取低 8 lane、q=1 取高 8 lane；结果 8 字节，rd 高 8 字节不变
                    let sh = esz * 8;
                    let round = 1i64 << (sh - 1); // RADDHN 舍入 = 1<<(窄宽-1)，qemu 实测
                    let off = if q == 1 { 8 } else { 0 };
                    for k in 0..(8 / esz) {
                        let ai = off + k * esz * 2;
                        let a = ugn_v(&va[ai..], esz * 2) as i64;
                        let b = ugn_v(&vb[ai..], esz * 2) as i64;
                        let v = if opcode == 0b011000 {
                            a.wrapping_sub(b)
                        } else {
                            let mut s = a + b;
                            if u == 1 {
                                s = s.wrapping_add(round);
                            }
                            s
                        };
                        let hi = ((v >> sh) as u64) & (((1u64 << sh) - 1).max(1));
                        out[k * esz..k * esz + esz].copy_from_slice(&hi.to_le_bytes()[..esz]);
                    }
                }
                0b100001 => {
                    // ADD (U=0) / SUB (U=1)
                    for k in 0..lanes {
                        let a = ugn_v(&va[k * esz..], esz);
                        let b = ugn_v(&vb[k * esz..], esz);
                        let v = if u == 1 { a.wrapping_sub(b) } else { a.wrapping_add(b) };
                        out[k * esz..k * esz + esz].copy_from_slice(&v.to_le_bytes()[..esz]);
                    }
                }
                0b100111 => {
                    // MUL
                    for k in 0..lanes {
                        let a = ugn_v(&va[k * esz..], esz);
                        let b = ugn_v(&vb[k * esz..], esz);
                        let v = a.wrapping_mul(b);
                        out[k * esz..k * esz + esz].copy_from_slice(&v.to_le_bytes()[..esz]);
                    }
                }
                0b011001 | 0b011011 => {
                    // SMAX/SMIN (U=0，有符号)、UMAX/UMIN (U=1)
                    let mx = opcode == 0b011001;
                    for k in 0..lanes {
                        let v = if u == 0 {
                            let a = sgn_v(&va[k * esz..], esz);
                            let b = sgn_v(&vb[k * esz..], esz);
                            let v0 = if mx { a.max(b) } else { a.min(b) };
                            v0 as u64
                        } else {
                            let a = ugn_v(&va[k * esz..], esz);
                            let b = ugn_v(&vb[k * esz..], esz);
                            if mx { a.max(b) } else { a.min(b) }
                        };
                        out[k * esz..k * esz + esz].copy_from_slice(&v.to_le_bytes()[..esz]);
                    }
                }
                0b101001 | 0b101011 => {
                    // SMAXP/UMAXP (101001)、SMINP/UMINP (101011)：成对最值，U 选有/无符号，qemu 实测
                    let mx = opcode == 0b101001;
                    let h = lanes / 2;
                    for k in 0..h {
                        let pick = |x: &[u8], i: usize| -> u64 {
                            if u == 0 { sgn_v(&x[i * esz..], esz) as u64 } else { ugn_v(&x[i * esz..], esz) }
                        };
                        let (a0, a1) = (pick(&va, 2 * k), pick(&va, 2 * k + 1));
                        let (b0, b1) = (pick(&vb, 2 * k), pick(&vb, 2 * k + 1));
                        let v1 = if mx { a0.max(a1) } else { a0.min(a1) };
                        let v2 = if mx { b0.max(b1) } else { b0.min(b1) };
                        out[k * esz..k * esz + esz].copy_from_slice(&v1.to_le_bytes()[..esz]);
                        out[(h + k) * esz..(h + k) * esz + esz].copy_from_slice(&v2.to_le_bytes()[..esz]);
                    }
                }
                0b000011 => {
                    // SQADD（U=0）/ UQADD（U=1）：按 lane 宽度饱和加
                    for k in 0..lanes {
                        let b = esz * 8;
                        let v: u64 = if u == 0 {
                            let a = sgn_v(&va[k * esz..], esz) as i128;
                            let b2 = sgn_v(&vb[k * esz..], esz) as i128;
                            let lo = -(1i128 << (b - 1));
                            let hi = (1i128 << (b - 1)) - 1;
                            (a + b2).clamp(lo, hi) as u64
                        } else {
                            let a = ugn_v(&va[k * esz..], esz) as i128;
                            let b2 = ugn_v(&vb[k * esz..], esz) as i128;
                            let m = ((1u128 << b) - 1) as i128;
                            if a + b2 > m { m as u64 } else { (a + b2) as u64 }
                        };
                        out[k * esz..k * esz + esz].copy_from_slice(&v.to_le_bytes()[..esz]);
                    }
                }
                0b001011 => {
                    // SQSUB（U=0）/ UQSUB（U=1）：按 lane 宽度饱和减
                    for k in 0..lanes {
                        let b = esz * 8;
                        let v: u64 = if u == 0 {
                            let a = sgn_v(&va[k * esz..], esz) as i128;
                            let b2 = sgn_v(&vb[k * esz..], esz) as i128;
                            let lo = -(1i128 << (b - 1));
                            let hi = (1i128 << (b - 1)) - 1;
                            (a - b2).clamp(lo, hi) as u64
                        } else {
                            let a = ugn_v(&va[k * esz..], esz) as i128;
                            let b2 = ugn_v(&vb[k * esz..], esz) as i128;
                            let s = a - b2;
                            if s < 0 { 0 } else { s as u64 }
                        };
                        out[k * esz..k * esz + esz].copy_from_slice(&v.to_le_bytes()[..esz]);
                    }
                }
                0b001100 => {
                    // SSUBW/USUBW（3-reg-same，U=0/1）：Vn 全 128 位宽 lane(2esz) - signext(Vm 窄 esz)
                    // q=1（SSUBW2）：窄源 Vm 取高 8 字节；q=0 用低 8 字节
                    let d = esz * 2;
                    let off = if q == 1 { 8 } else { 0 };
                    let ld = 8 / esz;
                    for k in 0..ld {
                        let a = if u == 1 { ugn_v(&va[k * d..], d) as i64 } else { sgn_v(&va[k * d..], d) };
                        let b = if u == 1 { ugn_v(&vb[off + k * esz..], esz) as i64 } else { sgn_v(&vb[off + k * esz..], esz) };
                        let s = (a - b) as u64;
                        out[k * d..k * d + d].copy_from_slice(&s.to_le_bytes()[..d]);
                    }
                }
                0b001101 | 0b001111 => {
                    // CMGT/CMHI (001101)、CMGE/CMHS (001111)：U=0 有符号 GT/GE，U=1 无符号 HI/HS
                    let eq_ok = opcode == 0b001111;
                    for k in 0..lanes {
                        let hit = if u == 0 {
                            let a = sgn_v(&va[k * esz..], esz);
                            let b = sgn_v(&vb[k * esz..], esz);
                            if eq_ok { a >= b } else { a > b }
                        } else {
                            let a = ugn_v(&va[k * esz..], esz);
                            let b = ugn_v(&vb[k * esz..], esz);
                            if eq_ok { a >= b } else { a > b }
                        };
                        if hit {
                            for j in 0..esz {
                                out[k * esz + j] = 0xFF;
                            }
                        }
                    }
                }
                0b100011 => {
                    // CMEQ（3 寄存器）：a == b
                    for k in 0..lanes {
                        let hit = ugn_v(&va[k * esz..], esz) == ugn_v(&vb[k * esz..], esz);
                        if hit {
                            for j in 0..esz {
                                out[k * esz + j] = 0xFF;
                            }
                        }
                    }
                }
                0b011101 => {
                    // SABD（U=0）/ UABD（U=1）：绝对差
                    for k in 0..lanes {
                        let v: u64 = if u == 0 {
                            (sgn_v(&va[k * esz..], esz) as i128 - sgn_v(&vb[k * esz..], esz) as i128).unsigned_abs() as u64
                        } else {
                            let a = ugn_v(&va[k * esz..], esz);
                            let b = ugn_v(&vb[k * esz..], esz);
                            a.max(b) - a.min(b)
                        };
                        out[k * esz..k * esz + esz].copy_from_slice(&v.to_le_bytes()[..esz]);
                    }
                }
                0b101111 => {
                    // ADDP：成对相加（前半 = Vn，后半 = Vm）
                    let h = lanes / 2;
                    for k in 0..h {
                        let v1 = ugn_v(&va[2 * k * esz..], esz).wrapping_add(ugn_v(&va[(2 * k + 1) * esz..], esz));
                        let v2 = ugn_v(&vb[2 * k * esz..], esz).wrapping_add(ugn_v(&vb[(2 * k + 1) * esz..], esz));
                        out[k * esz..k * esz + esz].copy_from_slice(&v1.to_le_bytes()[..esz]);
                        out[(h + k) * esz..(h + k) * esz + esz].copy_from_slice(&v2.to_le_bytes()[..esz]);
                    }
                }
                0b110011 | 0b110101 | 0b110111 | 0b111111 | 0b111101 | 0b111001 | 0b111110 | 0b110001 => {
                    // 向量浮点 3 寄存器（size 编码：0=fadd/fmul/fdiv/fmax/fmla f32，1=f64，
                    // 2=fsub/fmin/fcmgt f32，3=f64；qemu 实测编码）
                    let fe = if size & 1 == 1 { 8usize } else { 4 };
                    let lanes_f = (if q == 1 { 16usize } else { 8 }) / fe;
                    let rdf = |b: &[u8], k: usize| -> f64 {
                        if fe == 4 { f32::from_le_bytes(b[k * 4..k * 4 + 4].try_into().unwrap()) as f64 } else { f64::from_le_bytes(b[k * 8..k * 8 + 8].try_into().unwrap()) }
                    };
                    let wrf = |out: &mut [u8], k: usize, v: f64| {
                        if fe == 4 { out[k * 4..k * 4 + 4].copy_from_slice(&(v as f32).to_le_bytes()); } else { out[k * 8..k * 8 + 8].copy_from_slice(&v.to_le_bytes()); }
                    };
                    match opcode {
                        0b110011 => {
                            // FMLA：acc = acc + a*b（f32 乘加各自舍入）
                            let mut acc = [0u8; 16];
                            acc[..8].copy_from_slice(&self.q[rd as usize][0].to_le_bytes());
                            acc[8..].copy_from_slice(&self.q[rd as usize][1].to_le_bytes());
                            for k in 0..lanes_f {
                                let (a, b) = (rdf(&va, k), rdf(&vb, k));
                                let c = rdf(&acc, k);
                                let r = if fe == 4 { ((c as f32) + (a as f32) * (b as f32)) as f64 } else { a * b + c };
                                wrf(&mut out, k, r);
                            }
                        }
                        0b110101 => {
                            // FADD (sz0/1) / FSUB (sz2/3)
                            let sub = size >= 2;
                            for k in 0..lanes_f {
                                let (a, b) = (rdf(&va, k), rdf(&vb, k));
                                let r: f64 = if fe == 4 { if sub { ((a as f32) - (b as f32)) as f64 } else { ((a as f32) + (b as f32)) as f64 } } else { if sub { a - b } else { a + b } };
                                wrf(&mut out, k, r);
                            }
                        }
                        0b110111 => {
                            for k in 0..lanes_f {
                                let (a, b) = (rdf(&va, k), rdf(&vb, k));
                                let r: f64 = if fe == 4 { ((a as f32) * (b as f32)) as f64 } else { a * b };
                                wrf(&mut out, k, r);
                            }
                        }
                        0b111111 => {
                            for k in 0..lanes_f {
                                let (a, b) = (rdf(&va, k), rdf(&vb, k));
                                let r: f64 = if fe == 4 { ((a as f32) / (b as f32)) as f64 } else { a / b };
                                wrf(&mut out, k, r);
                            }
                        }
                        0b111101 => {
                            if u == 1 {
                                // FMAXP (sz0/1) / FMINP (sz2/3)：成对（前半取自 Vn，后半取自 Vm）
                                let mn = size >= 2;
                                let h = lanes_f / 2;
                                for k in 0..h {
                                    let (a1, a2) = (rdf(&va, 2 * k), rdf(&va, 2 * k + 1));
                                    let (b1, b2) = (rdf(&vb, 2 * k), rdf(&vb, 2 * k + 1));
                                    let r1 = if mn { a1.min(a2) } else { a1.max(a2) };
                                    let r2 = if mn { b1.min(b2) } else { b1.max(b2) };
                                    wrf(&mut out, k, r1);
                                    wrf(&mut out, h + k, r2);
                                }
                            } else {
                            // FMAX (sz0/1) / FMIN (sz2/3)
                            let mn = size >= 2;
                            for k in 0..lanes_f {
                                let (a, b) = (rdf(&va, k), rdf(&vb, k));
                                let r = if mn { a.min(b) } else { a.max(b) };
                                wrf(&mut out, k, r);
                            }
                            }
                        }
                        0b110001 => {
                            // FMAXNMP (sz0/1) / FMINNMP (sz2/3)：成对，NaN 传播
                            let mn = size >= 2;
                            let h = lanes_f / 2;
                            for k in 0..h {
                                let (a1, a2) = (rdf(&va, 2 * k), rdf(&va, 2 * k + 1));
                                let (b1, b2) = (rdf(&vb, 2 * k), rdf(&vb, 2 * k + 1));
                                let r1 = if a1.is_nan() || a2.is_nan() { f64::NAN } else if mn { a1.min(a2) } else { a1.max(a2) };
                                let r2 = if b1.is_nan() || b2.is_nan() { f64::NAN } else if mn { b1.min(b2) } else { b1.max(b2) };
                                wrf(&mut out, k, r1);
                                wrf(&mut out, h + k, r2);
                            }
                        }
                        0b111001 => {
                            // FCMGT：a > b
                            for k in 0..lanes_f {
                                let (a, b) = (rdf(&va, k), rdf(&vb, k));
                                if a > b {
                                    for j in 0..fe {
                                        out[k * fe + j] = 0xFF;
                                    }
                                }
                            }
                        }
                        _ => {
                            // FSQRT
                            for k in 0..lanes_f {
                                let a = rdf(&va, k);
                                let r: f64 = if fe == 4 { ((a as f32).sqrt()) as f64 } else { a.sqrt() };
                                wrf(&mut out, k, r);
                            }
                        }
                    }
                }
                0b110110 if rm == 1 && u == 0 && size == 0 => {
                    // SCVTF（rm=1，sz0）：s32 → f32
                    for k in 0..4 {
                        let v = i32::from_le_bytes(va[k * 4..k * 4 + 4].try_into().unwrap());
                        out[k * 4..k * 4 + 4].copy_from_slice(&(v as f32).to_le_bytes());
                    }
                }
                0b110010 if rm == 1 && u == 0 && size == 0 => {
                    // FCVTAS（rm=1，sz0）：f32 → s32（就近取整）
                    for k in 0..4 {
                        let a = f32::from_le_bytes(va[k * 4..k * 4 + 4].try_into().unwrap());
                        out[k * 4..k * 4 + 4].copy_from_slice(&(a.round() as i64 as i32).to_le_bytes());
                    }
                }
                0b100101 => {
                    // MLA（U=0）/ MLS（U=1）：acc(rd) = acc ± a*b，qemu 实测
                    let mut acc = [0u8; 16];
                    acc[..8].copy_from_slice(&self.q[rd as usize][0].to_le_bytes());
                    acc[8..].copy_from_slice(&self.q[rd as usize][1].to_le_bytes());
                    for k in 0..lanes {
                        let a = sgn_v(&va[k * esz..], esz) as i64;
                        let b = sgn_v(&vb[k * esz..], esz) as i64;
                        let c = sgn_v(&acc[k * esz..], esz) as i64;
                        let v = if u == 0 { c.wrapping_add(a.wrapping_mul(b)) } else { c.wrapping_sub(a.wrapping_mul(b)) };
                        out[k * esz..k * esz + esz].copy_from_slice(&(v as u64).to_le_bytes()[..esz]);
                    }
                }
                0b100000 => {
                    // SMLAL/UMLAL/SMLSL/UMLSL：acc(rd) = acc + a*b；esz=窄 lane 宽，q=1 时窄源取高 8 字节
                    let d = esz * 2;
                    let off = if q == 1 { 8 } else { 0 };
                    let ld = 8 / esz;
                    let mut accb = [0u8; 16];
                    accb[..8].copy_from_slice(&self.q[rd as usize][0].to_le_bytes());
                    accb[8..].copy_from_slice(&self.q[rd as usize][1].to_le_bytes());
                    for k in 0..ld {
                        let acc = &accb[k * d..k * d + d]; // SMLAL 累加器 = rd
                        let b = &va[off + k * esz..off + k * esz + esz];
                        let c = &vb[off + k * esz..off + k * esz + esz];
                        let av = if u == 1 { ugn_v(acc, d) as i128 } else { sgn_v(acc, d) as i128 };
                        let bv = if u == 1 { ugn_v(b, esz) as i128 } else { sgn_v(b, esz) as i128 };
                        let cv = if u == 1 { ugn_v(c, esz) as i128 } else { sgn_v(c, esz) as i128 };
                        let s = (av + bv * cv) as u64;
                        out[k * d..k * d + d].copy_from_slice(&s.to_le_bytes()[..d]);
                    }
                }
                0b110000 => {
                    // UMULL/SMULL：加宽乘；esz=窄 lane 宽，q=1 时窄源取高 8 字节
                    let d = esz * 2;
                    let off = if q == 1 { 8 } else { 0 };
                    let ld = 8 / esz;
                    for k in 0..ld {
                        let a = &va[off + k * esz..off + k * esz + esz];
                        let b = &vb[off + k * esz..off + k * esz + esz];
                        let p: i128 = if u == 1 {
                            (ugn_v(a, esz) as i128) * (ugn_v(b, esz) as i128)
                        } else {
                            (sgn_v(a, esz) as i128) * (sgn_v(b, esz) as i128)
                        };
                        out[k * d..k * d + d].copy_from_slice(&((p as u64).to_le_bytes()[..d]));
                    }
                }
                0b101110 => {
                    // rm==0：ABS（U=0）/ NEG（U=1）；rm==1：FCVTZS（f32→s32 截断饱和）；rm==0x18：ADDV
                    if rm == 0 {
                        for k in 0..lanes {
                            let v: u64 = if u == 0 {
                                let s = sgn_v(&va[k * esz..], esz);
                                (s.unsigned_abs()) as u64
                            } else {
                                (-sgn_v(&va[k * esz..], esz)) as u64
                            };
                            out[k * esz..k * esz + esz].copy_from_slice(&v.to_le_bytes()[..esz]);
                        }
                    } else if rm == 1 && u == 0 && size == 2 {
                        // FCVTZS：f32 → s32 截断（超界饱和）
                        for k in 0..4 {
                            let a = f32::from_le_bytes(va[k * 4..k * 4 + 4].try_into().unwrap());
                            let v = if a.is_nan() {
                                0i32
                            } else if a >= 2147483648.0 {
                                i32::MAX
                            } else if a <= -2147483649.0 {
                                i32::MIN
                            } else {
                                a.trunc() as i32
                            };
                            out[k * 4..k * 4 + 4].copy_from_slice(&v.to_le_bytes());
                        }
                    } else if rm == 0b10001 {
                    // ADDV（across-lanes 求和归约；SQDMULH 是 101101，不冲突）
                    let mut s: u64 = 0;
                    for k in 0..lanes {
                        s = s.wrapping_add(ugn_v(&va[k * esz..], esz));
                    }
                    out[0..esz].copy_from_slice(&s.to_le_bytes()[..esz]);
                    } else {
                        panic!("unimplemented vec3 op 101110 rm={} insn={:#x}", rm, i);
                    }
                }
                0b010010 => {
                    // CLS (U=0) / CLZ (U=1)，零立即数形式（bits20-16=0）
                    for k in 0..lanes {
                        let v = match esz {
                            1 => (va[k] as u8) as u64,
                            2 => ((va[2 * k] as u16 | (va[2 * k + 1] as u16) << 8) as u16) as u64,
                            4 => u32::from_le_bytes(va[k * 4..k * 4 + 4].try_into().unwrap()) as u64,
                            _ => u64::from_le_bytes(va[k * 8..k * 8 + 8].try_into().unwrap()),
                        };
                        let r = if u == 1 {
                            v.leading_zeros() as u64 - (64 - 8 * esz.min(8)) as u64 // CLZ 按 lane 宽度
                        } else {
                            let sv = match esz {
                                1 => (v as u8) as i8 as i64,
                                2 => (v as u16) as i16 as i64,
                                4 => (v as u32) as i32 as i64,
                                _ => v as i64,
                            };
                            let bits = esz * 8;
                            let sb = (sv >> (bits - 1)) & 1;
                            let x = if sb == 1 { (!v) & ((1u64 << bits) - 1) } else { v };
                            x.leading_zeros() as u64 - (64 - bits) as u64 - 1 // CLS 按 lane 宽度
                        };
                        let e = esz.min(8);
                        out[k * e..k * e + e].copy_from_slice(&(r.to_le_bytes())[..e]);
                    }
                }
                0b101010 => {
                    if rm == 0 {
                        // CMLT #0（U=0，有符号 < 0）
                        for k in 0..lanes {
                            let sv = match esz {
                                1 => (va[k] as i8) as i64,
                                2 => ((va[2 * k] as u16 | (va[2 * k + 1] as u16) << 8) as u16) as i16 as i64,
                                4 => (u32::from_le_bytes(va[k * 4..k * 4 + 4].try_into().unwrap())) as i32 as i64,
                                _ => (u64::from_le_bytes(va[k * 8..k * 8 + 8].try_into().unwrap())) as i64,
                            };
                            if sv < 0 {
                                for j in 0..esz {
                                    out[k * esz + j] = 0xFF;
                                }
                            }
                        }
                    } else {
                        // UMAXV/UMINV（across-lanes 最值归约，bit16: 0=max 1=min）
                        let mx = (i >> 16) & 1 == 0;
                        let mut m = ugn_v(&va[0..], esz);
                        for k in 1..lanes {
                            let v = ugn_v(&va[k * esz..], esz);
                            m = if mx { m.max(v) } else { m.min(v) };
                        }
                        out[0..esz].copy_from_slice(&m.to_le_bytes()[..esz]);
                    }
                }
                0b100010 | 0b100110 => {
                    // 零立即数比较（bits20-16=00000）：
                    // 100010: U=0 CMGT(>0) / U=1 CMLE(<=0)；100110: CMEQ(==0)
                    if rm != 0 {
                        // FRINTx 向量（bits20-16=00001）：op 0b100010 → N(sz0/1)/A 或 P/I(sz2/3)；
                        // op 0b100110 → M(sz0/1) 或 Z/X(sz2/3)。fe 由 bit22 定，U 区分变体。
                        let fe = if (i >> 22) & 1 == 1 { 8usize } else { 4 };
                        let lanes_f = (if (i >> 30) & 1 == 1 { 16usize } else { 8 }) / fe;
                        let rint_n = |x: f64| -> f64 {
                            if !x.is_finite() { return x; }
                            let t = x.trunc(); let f = x - t;
                            if f.abs() < 0.5 { t }
                            else if f.abs() > 0.5 { if x > 0.0 { t + 1.0 } else { t - 1.0 } }
                            else { if (t as i64) % 2 == 0 { t } else if x > 0.0 { t + 1.0 } else { t - 1.0 } }
                        };
                        for k in 0..lanes_f {
                            let x = if fe == 4 {
                                f32::from_le_bytes(va[k * 4..k * 4 + 4].try_into().unwrap()) as f64
                            } else {
                                f64::from_le_bytes(va[k * 8..k * 8 + 8].try_into().unwrap())
                            };
                            let r = if !x.is_finite() { x } else {
                                // FRINTx 表（qemu 实测）：bit23==bit22 → N/A/M/X，不同 → P/Z/I
                                let t = ((i >> 23) ^ (i >> 22)) & 1;
                                match (opcode, u, t) {
                                    (0b100010, 0, 0) => rint_n(x),  // FRINTN(RN)
                                    (0b100010, 0, _) => x.ceil(),   // FRINTP(+∞)
                                    (0b100010, 1, _) => x.round(),  // FRINTA(舍入远离零)
                                    (0b100110, 0, 0) => x.floor(),  // FRINTM(-∞)
                                    (0b100110, 0, _) => x.trunc(),  // FRINTZ(向零)
                                    (0b100110, 1, _) => rint_n(x),  // FRINTX / FRINTI(按 FPCR=RN)
                                    _ => x.trunc(),
                                }
                            };
                            if fe == 4 {
                                out[k * 4..k * 4 + 4].copy_from_slice(&(r as f32).to_le_bytes());
                            } else {
                                out[k * 8..k * 8 + 8].copy_from_slice(&r.to_le_bytes());
                            }
                        }
                    } else {
                    for k in 0..lanes {
                        let sv = match esz {
                            1 => (va[k] as i8) as i64,
                            2 => ((va[2 * k] as u16 | (va[2 * k + 1] as u16) << 8) as u16) as i16 as i64,
                            4 => (u32::from_le_bytes(va[k * 4..k * 4 + 4].try_into().unwrap())) as i32 as i64,
                            _ => (u64::from_le_bytes(va[k * 8..k * 8 + 8].try_into().unwrap())) as i64,
                        };
                        let hit = if opcode == 0b100110 {
                            if u == 1 { sv <= 0 } else { sv == 0 } // CMLE #0 (U=1) / CMEQ #0 (U=0)
                        } else if u == 0 {
                            // CMGT #0：> 0
                            sv > 0
                        } else {
                            // CMGE #0：>= 0（qemu 实测 U=1 opcode=100010）
                            sv >= 0
                        };
                        if hit {
                            for j in 0..esz {
                                out[k * esz + j] = 0xFF;
                            }
                        }
                    }
                    }
                }
                0b010001 | 0b010011 | 0b010111 => {
                    // SSHL/USHL (010001)：左移 wrapping；SQSHL/UQSHL (010011)：左移饱和；
                    // SQRSHL/UQRSHL (010111)：饱和移位，量带符号（正=左移，负=右移舍入）
                    let maxv = match esz { 1 => 0x7Fu64, 2 => 0x7FFF, 4 => 0x7FFF_FFFF, _ => 0x7FFF_FFFF_FFFF_FFFF };
                    let minv = match esz { 1 => 0x80u64, 2 => 0x8000, 4 => 0x8000_0000, _ => 0x8000_0000_0000_0000 };
                    let umax = match esz { 1 => 0xFFu64, 2 => 0xFFFF, 4 => 0xFFFF_FFFF, _ => u64::MAX };
                    for k in 0..lanes {
                        let uv = ugn_v(&va[k * esz..], esz);
                        let amt = if u == 0 { sgn_v(&vb[k * esz..], esz) } else { ugn_v(&vb[k * esz..], esz) as i64 };
                        if std::env::var("VELA_DBG").is_ok() && opcode == 0b010111 { eprintln!("DBG3 esz={} k={} uv={:x} amt={} opcode={:x}", esz, k, uv, amt, opcode); }
                        let sat_u = |v: u128| -> u64 { if v > umax as u128 { umax } else { v as u64 } };
                        let smin = match esz { 1 => -128i128, 2 => -32768, 4 => -2147483648, _ => -9223372036854775808 };
                        let sat_s = |v: i128| -> u64 { if v > maxv as i128 { maxv } else if v < smin { minv } else { v as u64 } };
                        let v = if u == 0 {
                            let sv = sgn_v(&va[k * esz..], esz) as i128;
                            if sv == 0 { 0 }
                            else if amt >= (esz * 8) as i64 { if opcode == 0b010001 { 0 } else if sv < 0 { minv } else { maxv } }
                            else if amt >= 0 {
                                if opcode == 0b010001 { if amt >= 128 { 0 } else { ((sv as i128) << amt) as i64 as u64 } } else { sat_s(sv << amt) }
                            } else {
                                let sh = (-amt) as u32;
                                if sh >= (esz * 8) as u32 { if sv < 0 { minv } else { 0 } }
                                else if sh == 0 { sv as u64 }
                                else {
                                    let t = 1i128 << (sh - 1);
                                    let s = sv + t;
                                    if opcode == 0b010001 { (s >> sh) as i64 as u64 } else { sat_s(s >> sh) }
                                }
                            }
                        } else {
                            if uv == 0 { 0 }
                            else if amt >= (esz * 8) as i64 { if opcode == 0b010001 { 0 } else { umax } }
                            else if amt >= 0 {
                                if opcode == 0b010001 { if amt >= 128 { 0 } else { ((uv as u128) << amt) as u64 } } else { sat_u((uv as u128) << amt) }
                            } else {
                                let sh = (-amt) as u32;
                                if sh >= (esz * 8) as u32 { 0 }
                                else if sh == 0 { uv }
                                else { sat_u(((uv as u128 + (1u128 << (sh - 1))) >> sh)) }
                            }
                        };
                        out[k * esz..k * esz + esz].copy_from_slice(&v.to_le_bytes()[..esz]);
                        if std::env::var("VELA_DBG").is_ok() && opcode == 0b010111 { eprintln!("DBG4 k={} v={:x} u={} sv={:x} amt={}", k, v, u, { if u == 0 { sgn_v(&va[k * esz..], esz) as u64 as u128 } else { ugn_v(&va[k * esz..], esz) as u128 } }, amt); }
                    }
                }
                                _ => panic!("unimplemented vec3 opcode={} insn={:#x}", opcode, i),
            }
            self.q[rd as usize][0] = u64::from_le_bytes(out[0..8].try_into().unwrap());
            self.q[rd as usize][1] = u64::from_le_bytes(out[8..16].try_into().unwrap());
        }
        else if i & 0x7F80_0000 == 0x5A80_0000 {
            // one-source：RBIT/REV16/REV32/REV/CLZ/CTZ（sf=0/1）
            let sf = i >> 31 & 1;
            let rn = (i >> 5) & 0x1F;
            let rd = i & 0x1F;
            let a = self.r(rn);
            let op = (i >> 10) & 0x3F;
            let v = match op {
                0b000000 => if sf == 1 { a.reverse_bits() } else { (a as u32).reverse_bits() as u64 },
                0b000001 => {
                    // REV16：每 2 字节 lane 内字节互换
                    if sf == 1 {
                        ((a & 0x00FF00FF00FF00FF) << 8) | ((a >> 8) & 0x00FF00FF00FF00FF)
                    } else {
                        let x = a as u32;
                        (((x & 0x00FF00FF) << 8) | ((x >> 8) & 0x00FF00FF)) as u64
                    }
                }
                0b000010 => {
                    // REV32（仅 64 位寄存器）
                    if sf == 1 {
                        ((a & 0x0000FFFF0000FFFF) << 16) | ((a >> 16) & 0x0000FFFF0000FFFF)
                    } else {
                        let x = a as u32;
                        x.swap_bytes() as u64
                    }
                }
                0b000011 => if sf == 1 { a.swap_bytes() } else { (a as u32).swap_bytes() as u64 },
                0b000100 => if sf == 1 { a.leading_zeros() as u64 } else { (a as u32).leading_zeros() as u64 },
                0b000101 => if sf == 1 { a.trailing_zeros() as u64 } else { (a as u32).trailing_zeros() as u64 },
                _ => panic!("unimplemented one-source op={:#x} insn={:#x}", op, i),
            };
            if sf == 1 { self.w(rd, v) } else { self.w32(rd, v as u32) }
        }
        else if i & 0xFFE0_001F == 0xD420_0000 {
            // BRK #imm：guest 断言/abort 触发，报告并终止
            std::eprintln!("[vela-cpu] guest BRK hit at pc={:#x} (assert/abort)", pc);
            self.exit_code = Some(134);
        }
        else {
            let mut fb = [0u8; 8]; mem.read(pc, &mut fb);
            panic!("unimplemented instruction {:#010x} at pc={:#x} (mem={:02x?})", i, pc, fb);
        }

        if jumped { None } else { Some(pc + 4) }
    }

    fn r_or_sp(&self, i: u32) -> u64 {
        if i == 31 { self.sp } else { self.x[i as usize] }
    }
    fn set_r_or_sp(&mut self, i: u32, v: u64) {
        if i == 31 { self.sp = v } else { self.x[i as usize] = v }
    }

    fn check_cond(&self, cond: u32) -> bool {
        match cond {
            0b0000 => self.z,                          // EQ
            0b0001 => !self.z,                         // NE
            0b0010 => self.c,                          // CS
            0b0011 => !self.c,                         // CC
            0b0100 => self.n,                          // MI
            0b0101 => !self.n,                         // PL
            0b0110 => self.v,                          // VS
            0b0111 => !self.v,                         // VC
            0b1000 => self.c && !self.z,               // HI
            0b1001 => !self.c || self.z,               // LS
            0b1010 => self.n == self.v,                // GE
            0b1011 => self.n != self.v,                // LT
            0b1100 => !self.z && self.n == self.v,     // GT
            0b1101 => self.z || self.n != self.v,      // LE
            0b1110 => true,                            // AL
            _ => panic!("cond NV"),
        }
    }

    fn set_flags(&mut self, val: u64, carry: bool, ovf: bool) {
        self.n = val >> 63 == 1;
        self.z = val == 0;
        self.c = carry;
        self.v = ovf;
    }
}

// ---------- 工具函数 ----------

#[inline]
fn sign_extend26(v: u32) -> i64 {
    sign_extend(v as i64, 26)
}
#[inline]
fn sign_extend19(v: u32) -> i64 {
    sign_extend(v as i64, 19)
}
#[inline]
fn sign_extend14(v: u32) -> i64 {
    sign_extend(v as i64, 14)
}
#[inline]
fn sign_extend(v: i64, bits: u32) -> i64 {
    let sh = 64 - bits;
    (v << sh) >> sh
}

#[inline]
fn mask(sf: bool) -> u64 {
    if sf { u64::MAX } else { 0xFFFF_FFFF }
}

#[inline]
fn add_with_carry(a: u64, b: u64, borrow_in: bool) -> (u64, bool, bool) {
    let (r1, c1) = a.overflowing_add(b);
    let (r2, c2) = r1.overflowing_add(borrow_in as u64);
    let carry = c1 || c2;
    let ovf = ((a ^ !b) & (a ^ r2)) >> 63 == 1;
    (r2, carry, ovf)
}

#[inline]
fn add_with_carry32(a: u32, b: u32, borrow_in: bool) -> (u32, bool, bool) {
    let (r1, c1) = a.overflowing_add(b);
    let (r2, c2) = r1.overflowing_add(borrow_in as u32);
    let carry = c1 || c2;
    let ovf = ((a ^ !b) & (a ^ r2)) >> 31 == 1;
    (r2, carry, ovf)
}

#[inline]
fn rotate_right(v: u64, r: u32, size: u32) -> u64 {
    let s = size as u32;
    let r = r % s;
    if r == 0 {
        return v & ((1u128 << s).wrapping_sub(1) as u64);
    }
    let mask = ((1u128 << s).wrapping_sub(1) as u64).min(u64::MAX);
    ((v >> r) | (v << (s - r))) & mask
}

fn shift_val(v: u64, t: u32, amt: u32, sf: bool) -> u64 {
    let m = mask(sf);
    let v = v & m;
    let amt = amt.min(if sf { 64 } else { 32 });
    match t {
        0 => (v << amt) & m,          // LSL
        1 => v >> amt.min(if sf { 63 } else { 31 }), // LSR
        2 => {
            let s = v as i64;
            if sf {
                ((s >> amt.min(63)) as u64) & m
            } else {
                (((s as i32) >> amt.min(31)) as u32 as u64) & m
            }
        }
        _ => rotate_right(v, amt, if sf { 64 } else { 32 }), // ROR
    }
}

/// 解码 ARM64 逻辑立即数的位掩码（N:immr:imms 编码，按 ARM 规范）。
fn decode_bitmask(n: u32, immr: u32, imms: u32, sf: bool) -> u64 {
    let combined = ((n as u64) << 6) | (!(imms as u64) & 0x3F);
    if combined == 0 {
        panic!("bitmask undefined: n={} imms={:#x}", n, imms);
    }
    let len = 63 - combined.leading_zeros(); // 最高位下标
    if len < 1 {
        panic!("bitmask len<1");
    }
    let esize = 1u64 << len;
    let levels = esize - 1;
    if (imms as u64 & levels) == levels {
        panic!("bitmask s==levels (n={} immr={} imms={})", n, immr, imms);
    }
    let s = imms as u64 & levels;
    let r = immr as u64 & levels;
    let welem = (1u64 << (s + 1)) - 1;
    let imm = rotate_right(welem, r as u32, esize as u32);
    let mut e = esize;
    let mut out = imm;
    while e < 64 {
        out |= out << e;
        e *= 2;
    }
    if sf { out } else { out & 0xFFFF_FFFF }
}

#[inline]
fn size_log2(size: u32, opc: u32) -> u32 {
    match size {
        0 => 0,
        1 => 1,
        2 => 2,
        _ => 3,
    }
}

fn mem_read<M: GuestMem>(mem: &mut M, addr: u64, n: usize) -> Vec<u8> {
    let mut b = [0u8; 32];
    debug_assert!(n <= 32);
    let n = n.min(32);
    mem.read(addr, &mut b[..n]);
    b[..n].to_vec()
}

#[inline]
fn d_to_gp(i: u32) -> bool { (i >> 16) & 0x1F == 6 } // bits20:16=6 → SIMD→GP
fn read_int(b: &[u8]) -> u64 {    match b.len() {
        1 => b[0] as u64,
        2 => u16::from_le_bytes([b[0], b[1]]) as u64,
        4 => u32::from_le_bytes([b[0], b[1], b[2], b[3]]) as u64,
        8 => u64::from_le_bytes([b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7]]),
        _ => panic!("bad width"),
    }
}

#[inline]
fn bytes_of(size: u32) -> usize { 1usize << size }
#[inline]
fn o0_field(i: u32) -> u32 { (i >> 15) & 1 }
