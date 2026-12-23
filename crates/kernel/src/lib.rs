//! Vela 用户态内核 —— 在进程内实现 Linux 系统调用语义。
//!
//! guest 程序的 UID 0（root）由本内核"演"出来：auxv 与 syscall 一律
//! 报告 UID/EUID/GID/EGID = 0。对外整个运行时只是宿主进程的普通内存，
//! 不向宿主内核索取任何特权。

use std::collections::HashMap;
use vela_cpu::GuestMem;

// ---------- aarch64 syscall 号 ----------
const SYS_GETCWD: u64 = 17;
const SYS_IOCTL: u64 = 29;
const SYS_READLINKAT: u64 = 78;
const SYS_NEWFSTATAT: u64 = 79;
const SYS_FSTAT: u64 = 80;
const SYS_EXIT: u64 = 93;
const SYS_EXIT_GROUP: u64 = 94;
const SYS_SET_TID_ADDRESS: u64 = 96;
const SYS_SET_ROBUST_LIST: u64 = 99;
const SYS_RSEQ: u64 = 293;
const SYS_CLOCK_GETTIME: u64 = 113;
const SYS_UNAME: u64 = 160;
const SYS_GETPID: u64 = 172;
const SYS_GETPPID: u64 = 173;
const SYS_GETUID: u64 = 174;
const SYS_GETEUID: u64 = 175;
const SYS_GETGID: u64 = 176;
const SYS_GETEGID: u64 = 177;
const SYS_GETTID: u64 = 178;
const SYS_SYSINFO: u64 = 179;
const SYS_RT_SIGPROCMASK: u64 = 135;
const SYS_RT_SIGACTION: u64 = 134;
const SYS_TGKILL: u64 = 131;
const SYS_OPENAT: u64 = 56;
const SYS_CLOSE: u64 = 57;
const SYS_READ: u64 = 63;
const SYS_WRITE: u64 = 64;
const SYS_WRITEV: u64 = 66;
const SYS_READV: u64 = 65;
const SYS_LSEEK: u64 = 62;
const SYS_FACCESSAT: u64 = 48;
const SYS_FCNTL: u64 = 25;
const SYS_MMAP: u64 = 222;
const SYS_MUNMAP: u64 = 215;
const SYS_MPROTECT: u64 = 226;
const SYS_MADVISE: u64 = 233;
const SYS_BRK: u64 = 214;
const SYS_PRCTL: u64 = 167;
const SYS_PRLIMIT64: u64 = 261;
const SYS_GETRANDOM: u64 = 278;

// errno（Linux 值的负数形式作为返回值）
const EBADF: i64 = -9;
const EINVAL: i64 = -22;
const ENOENT: i64 = -2;
const ENOTTY: i64 = -25;

const PAGE: u64 = 4096;

extern "C" {
    fn write(fd: i32, buf: *const u8, count: usize) -> isize;
    fn read(fd: i32, buf: *mut u8, count: usize) -> isize;
    fn open(path: *const i8, flags: i32, ...) -> i32;
    fn close(fd: i32) -> i32;
    fn lseek(fd: i32, off: i64, whence: i32) -> i64;
    fn isatty(fd: i32) -> i32;
    fn getrandom(buf: *mut u8, len: usize, flags: u32) -> isize;
}

/// guest 物理内存：稀疏分页 —— 只为实际用到的 4KB 页分配宿主内存，
/// guest 的 64 位 VA 空间可以很大而宿主内存占用很小。
pub struct Memory {
    pages: std::collections::HashMap<u64, Box<[u8; PAGE as usize]>>,
}

impl Memory {
    pub fn new(_base: u64, _size: u64) -> Self {
        Memory { pages: std::collections::HashMap::new() }
    }
    fn page_mut(&mut self, idx: u64) -> &mut [u8; PAGE as usize] {
        self.pages.entry(idx).or_insert_with(|| Box::new([0u8; PAGE as usize]))
    }
    fn page(&self, idx: u64) -> Option<&[u8; PAGE as usize]> {
        self.pages.get(&idx).map(|p| &**p)
    }
    /// 跨页安全读
    pub fn read_bytes(&self, addr: u64, len: usize) -> Vec<u8> {
        let mut out = vec![0u8; len];
        let mut done = 0usize;
        while done < len {
            let a = addr + done as u64;
            let in_page = (a & (PAGE - 1)) as usize;
            let n = ((PAGE as usize) - in_page).min(len - done);
            let idx = a / PAGE;
            let pg = self.pages.get(&idx).map(|p| &**p);
            match pg {
                Some(p) => out[done..done + n].copy_from_slice(&p[in_page..in_page + n]),
                // 未映射页按需补零（等同匿名内存 MAP_NORESERVE 语义；M1 简化）
                None => {} // out 已是 0
            }
            done += n;
        }
        out
    }
    /// 跨页安全写
    pub fn write_bytes(&mut self, addr: u64, buf: &[u8]) {
        let watch = std::env::var("VELA_WATCH").ok();
if let Some(w) = &watch {
    let mut it = w.split(':');
    let ws: u64 = it.next().and_then(|v| u64::from_str_radix(v.trim_start_matches("0x"), 16).ok()).unwrap_or(0);
    let we: u64 = it.next().and_then(|v| u64::from_str_radix(v.trim_start_matches("0x"), 16).ok()).unwrap_or(0);
    if addr >= ws && addr + (buf.len() as u64) <= we {
        std::eprintln!("WATCH write addr={:#x} len={} buf={:02x?}", addr, buf.len(), &buf[..buf.len().min(16)]);
    }
}
        let mut done = 0usize;
        while done < buf.len() {
            let a = addr + done as u64;
            let in_page = (a & (PAGE - 1)) as usize;
            let n = ((PAGE as usize) - in_page).min(buf.len() - done);
            let idx = a / PAGE;
            let pg = self.page_mut(idx);
            pg[in_page..in_page + n].copy_from_slice(&buf[done..done + n]);
            done += n;
        }
    }
    /// 读 guest 侧 C 字符串
    pub fn read_cstr(&self, addr: u64) -> String {
        let mut s = Vec::new();
        let mut a = addr;
        loop {
            let b = self.read_bytes(a, 1)[0];
            if b == 0 { break; }
            s.push(b);
            a += 1;
        }
        String::from_utf8_lossy(&s).into_owned()
    }
}

impl GuestMem for Memory {
    fn read(&self, addr: u64, buf: &mut [u8]) {
        let got = self.read_bytes(addr, buf.len());
        buf.copy_from_slice(&got);
    }
    fn write(&mut self, addr: u64, buf: &[u8]) {
        self.write_bytes(addr, buf);
    }
}

/// 加载静态 aarch64 ELF 到内存，返回 (入口点, brk 起点, phdr 信息)。
pub fn load_elf(mem: &mut Memory, elf: &[u8]) -> (u64, u64, u64, u64, u64) {
    assert_eq!(&elf[0..4], b"\x7fELF", "not an ELF");
    assert_eq!(elf[4], 2, "not 64-bit");
    assert_eq!(elf[5], 1, "not little-endian");
    let rd = |o: usize| -> u64 {
        let mut b = [0u8; 8];
        b.copy_from_slice(&elf[o..o + 8]);
        u64::from_le_bytes(b)
    };
    let rd32 = |o: usize| -> u32 {
        let mut b = [0u8; 4];
        b.copy_from_slice(&elf[o..o + 4]);
        u32::from_le_bytes(b)
    };
    let rd16 = |o: usize| -> u16 {
        let mut b = [0u8; 2];
        b.copy_from_slice(&elf[o..o + 2]);
        u16::from_le_bytes(b)
    };
    let e_type = rd16(16);
    let e_phoff = rd(32) as usize;
    let e_phentsize = rd16(54) as usize;
    let e_phnum = rd16(56) as usize;
    let e_entry = rd(24);

    let load_base: u64 = if e_type == 3 { 0x4000_0000 } else { 0 }; // PIE 基址
    let mut max_end = 0u64;
    let mut phdr_vaddr = 0u64;
    for i in 0..e_phnum {
        let ph = e_phoff + i * e_phentsize;
        let p_type = rd32(ph);
        let p_offset = rd(ph + 8);
        let p_vaddr = rd(ph + 16);
        let p_filesz = rd(ph + 32);
        let p_memsz = rd(ph + 40);
        if p_type == 1 {
            // PT_LOAD
            let dst = load_base + p_vaddr;
            mem.write_bytes(dst, &elf[p_offset as usize..(p_offset + p_filesz) as usize]);
            max_end = max_end.max(dst + p_memsz);
            if phdr_vaddr == 0 && rd32(ph + 4) == 0x6474e550 { /* PT_GNU_EH_FRAME, skip */ }
            if phdr_vaddr == 0 && i == 0 && p_offset == 0 {
                phdr_vaddr = dst; // 第一个 LOAD 通常含 ELF header + phdr
            }
        } else if p_type == 4 {
            // PT_NOTE
        } else if p_type == 0x6474e551 || p_type == 0x6474e550 {
            // GNU_STACK / GNU_EH_FRAME
        }
        if p_type == 3 {
            // PT_INTERP —— 静态 ELF 不应有；遇到则暂不支持
            panic!("dynamic ELF (PT_INTERP) not supported yet — use static binary");
        }
    }
    // AT_PHDR：phdr 表映射在第一个 LOAD 段内，虚拟地址 = 首段基址 + e_phoff
    let phdr_va = if phdr_vaddr != 0 { phdr_vaddr + e_phoff as u64 } else { load_base + e_phoff as u64 };
    (load_base + e_entry, max_end, phdr_va, e_phnum as u64, e_phentsize as u64)
}

/// 进程镜像：内存 + CPU 运行所需的一切。
pub struct Process {
    pub mem: Memory,
    pub entry: u64,
    pub stack_top: u64,
    brk: u64,
    mmap_top: u64,
    fds: HashMap<i32, ()>, // 已跟踪 fd（0/1/2 直通）
}

pub const STACK_TOP: u64 = 0x0000_0007_ffff_0000;
pub const MMAP_TOP: u64 = 0x0000_0007_f000_0000;
pub const MEM_BASE: u64 = 0x4000_0000;
pub const MEM_SIZE: u64 = 0x0000_0004_0000_0000; // 1GB guest VA 空间

impl Process {
    pub fn spawn(elf: &[u8], argv: &[String], envp: &[String]) -> Self {
        let mut mem = Memory::new(MEM_BASE, MEM_SIZE);
        let (entry, brk_start, phdr_addr, phnum, phentsize) = load_elf(&mut mem, elf);

        // 构造栈：argv/envp/auxv
        let mut top = STACK_TOP;
        let put = |mem: &mut Memory, v: &str, top: &mut u64| {
            let b = v.as_bytes();
            *top -= (b.len() + 1) as u64;
            mem.write_bytes(*top, b);
            mem.write_bytes(*top + b.len() as u64, &[0]);
            *top
        };
        let mut arg_ptrs = vec![];
        for a in argv {
            let p = put(&mut mem, a, &mut top);
            arg_ptrs.push(p);
        }
        let mut env_ptrs = vec![];
        for e in envp {
            let p = put(&mut mem, e, &mut top);
            env_ptrs.push(p);
        }
        // AT_RANDOM 数据
        top -= 16;
        let rand_ptr = top;
        let rnd: [u8; 16] = rand_bytes();
        mem.write_bytes(rand_ptr, &rnd);
        let execfn = arg_ptrs.last().copied().unwrap_or(0);

        let mut auxv: Vec<(u64, u64)> = vec![
            (3, phdr_addr),           // AT_PHDR
            (4, phentsize),           // AT_PHENT
            (5, phnum),               // AT_PHNUM
            (6, PAGE),                // AT_PAGESZ
            (7, 0),                   // AT_BASE
            (8, 0),                   // AT_FLAGS
            (9, entry),               // AT_ENTRY
            (11, 0),                  // AT_UID
            (12, 0),                  // AT_EUID
            (13, 0),                  // AT_GID
            (14, 0),                  // AT_EGID
            (15, 0),                  // AT_HWCAP? 实际 hwcap 编号是 16
            (16, 0),                  // AT_HWCAP
            (17, 100),                // AT_CLKTCK
            (23, 0),                  // AT_SECURE
            (25, rand_ptr),           // AT_RANDOM
            (31, execfn),             // AT_EXECFN
            (0, 0),                   // AT_NULL
        ];

        let n = ((arg_ptrs.len() + env_ptrs.len()) * 8 + (auxv.len() + 1) * 16 + 8) as u64;
        top -= n;
        top &= !0xF; // 16 字节对齐

        let mut p = top;
        let mut push = |mem: &mut Memory, p: &mut u64, v: u64| {
            mem.write_bytes(*p, &v.to_le_bytes());
            *p += 8;
        };
        push(&mut mem, &mut p, arg_ptrs.len() as u64);
        for a in &arg_ptrs {
            push(&mut mem, &mut p, *a);
        }
        push(&mut mem, &mut p, 0);
        for e in &env_ptrs {
            push(&mut mem, &mut p, *e);
        }
        push(&mut mem, &mut p, 0);
        for (k, v) in &auxv {
            push(&mut mem, &mut p, *k);
            push(&mut mem, &mut p, *v);
        }

        if std::env::var("VELA_SYSTRACE").is_ok() {
            for k in 0..40u64 {
                let v = mem.read_bytes(top + k * 8, 8);
                let w = u64::from_le_bytes(v.try_into().unwrap());
                std::eprintln!("STACK[{} @{:x}] = {:#x}", k, top + k * 8, w);
            }
        }

        Process {
            mem,
            entry,
            stack_top: top,
            brk: (brk_start + PAGE - 1) & !(PAGE - 1),
            mmap_top: MMAP_TOP,
            fds: HashMap::new(),
        }
    }

    /// 处理一条 svc 系统调用。返回值写 x0；exit 系设置 cpu.exit_code。
    pub fn syscall(&mut self, cpu: &mut vela_cpu::Cpu) -> i64 {
        let num = cpu.x[8];
        let a = |i: usize| cpu.x[i];
        {
            if std::env::var("VELA_SYSTRACE").is_ok() {
                std::eprintln!("SYS {} a0={:#x} a1={:#x} a2={:#x} pc={:#x} lr={:#x}", num, a(0), a(1), a(2), cpu.pc, cpu.x[30]);
            }
            match num {
            SYS_EXIT | SYS_EXIT_GROUP => {
                cpu.exit_code = Some(a(0) as i64);
                0
            }
            SYS_WRITE => {
                let fd = a(0) as i32;
                let buf = self.mem.read_bytes(a(1), a(2) as usize);
                let r = (unsafe { write(fd, buf.as_ptr(), buf.len()) }) as i64;
                r
            }
            SYS_WRITEV => {
                let fd = a(0) as i32;
                let mut total = 0i64;
                let cnt = a(2) as usize;
                for i in 0..cnt {
                    let iov = a(1) + (i as u64) * 16;
                    let b = self.mem.read_bytes(iov, 16);
                    let base = u64::from_le_bytes(b[0..8].try_into().unwrap());
                    let len = u64::from_le_bytes(b[8..16].try_into().unwrap()) as usize;
                    let buf = self.mem.read_bytes(base, len);
                    if std::env::var("VELA_SYSTRACE").is_ok() {
                        std::eprintln!("  WRITEV fd={} base={:#x} len={} head={:02x?}", fd, base, len, &buf[..buf.len().min(64)]);
                    }
                let r = (unsafe { write(fd, buf.as_ptr(), buf.len()) }) as i64;
                    if r < 0 { return r; }
                    total += r;
                }
                total
            }
            SYS_READ => {
                let fd = a(0) as i32;
                let len = a(2) as usize;
                let mut buf = vec![0u8; len];
                let r = unsafe { read(fd, buf.as_mut_ptr(), len) };
                if r > 0 {
                    self.mem.write_bytes(a(1), &buf[..r as usize]);
                }
                r as i64
            }
            SYS_OPENAT => {
                let path = self.mem.read_cstr(a(1));
                let mut cpath = path.into_bytes();
                cpath.push(0);
                let r = unsafe { open(cpath.as_ptr().cast(), a(2) as i32, a(3) as u32) };
                if r >= 0 {
                    self.fds.insert(r, ());
                }
                r as i64
            }
            SYS_CLOSE => {
                let fd = a(0) as i32;
                self.fds.remove(&fd);
                let r = (unsafe { close(fd) }) as i64;
                r
            }
            SYS_LSEEK => unsafe { lseek(a(0) as i32, a(1) as i64, a(2) as i32) },
            SYS_BRK => {
                let req = a(0);
                if req != 0 {
                    // Linux 语义：成功返回新断点（可小于当前，即收缩）
                    self.brk = req;
                }
                self.brk as i64
            }
            SYS_MMAP => {
                // 简化：忽略 addr 提示，从 mmap_top 向下分配
                let len = (a(1) + PAGE - 1) & !(PAGE - 1);
                self.mmap_top -= len;
                let ret = self.mmap_top;
                if a(4) & 0x20 != 0 {
                    // MAP_ANONYMOUS：页已清零
                }
                ret as i64
            }
            SYS_MUNMAP => 0,
            SYS_MPROTECT | SYS_MADVISE => 0,
            SYS_UNAME => {
                let s = b"Linux\0";
                // struct utsname: 6 个 65 字节字段
                let mut buf = vec![0u8; 6 * 65];
                buf[..s.len()].copy_from_slice(s);
                // nodename/release/version/machine
                let rel = b"6.1.0-vela\0";
                buf[65..65 + rel.len()].copy_from_slice(rel);
                let ver = b"#1 SMP Vela user-space kernel\0";
                buf[130..130 + ver.len()].copy_from_slice(ver);
                let mach = b"aarch64\0";
                buf[260..260 + mach.len()].copy_from_slice(mach);
                self.mem.write_bytes(a(0), &buf);
                0
            }
            SYS_SET_ROBUST_LIST => 0, // 99
            SYS_RSEQ => 0, // 293
            SYS_SET_TID_ADDRESS => 1, // tid = 1
            SYS_RT_SIGPROCMASK => 0,
            SYS_RT_SIGACTION => 0, // 134
            SYS_TGKILL => 0, // 131：abort 路径只用来发信号，假装成功
            SYS_IOCTL => {
                if (unsafe { isatty(a(0) as i32) }) == 1 { 0 } else { ENOTTY }
            }
            SYS_GETPID | SYS_GETTID => 1,
            SYS_GETPPID => 0,
            // —— guest 永远是 root ——
            SYS_GETUID | SYS_GETEUID | SYS_GETGID | SYS_GETEGID => 0,
            SYS_CLOCK_GETTIME => {
                // clk_id=a(0), timespec 在 a(1)
                let now = std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap();
                self.mem.write_bytes(a(1), &now.as_secs().to_le_bytes());
                self.mem.write_bytes(a(1) + 8, &now.subsec_nanos().to_le_bytes());
                0
            }
            SYS_GETRANDOM => {
                let len = a(1) as usize;
                let buf = rand_bytes_n(len);
                self.mem.write_bytes(a(0), &buf);
                len as i64
            }
            SYS_PRLIMIT64 | SYS_SYSINFO | SYS_PRCTL => 0,
            SYS_FCNTL => 0,
            SYS_FACCESSAT => 0,
            SYS_FSTAT | SYS_NEWFSTATAT => {
                // 返回一个"看起来合法"的 stat：用户 uid/gid=0，mode 尽量合理。
                // 静态 musl/glibc 程序主要用它判 isatty 与设备。
                let addr = if num == SYS_FSTAT { a(1) } else { a(2) };
                let fd = if num == SYS_FSTAT { a(0) } else { a(0) };
                let mut buf = vec![0u8; 128];
                // aarch64 struct stat 布局（部分关键字段偏移）：
                // st_dev:0 st_ino:8 st_mode:16 st_uid:24 st_gid:28 st_size:48
                let mode: u32 = if (unsafe { isatty(fd as i32) }) == 1 {
                    0o020620 // char device (tty)
                } else {
                    0o100644 // regular file
                };
                buf[16..20].copy_from_slice(&mode.to_le_bytes());
                buf[24..28].copy_from_slice(&0u32.to_le_bytes()); // uid=0 (root)
                buf[28..32].copy_from_slice(&0u32.to_le_bytes()); // gid=0
                self.mem.write_bytes(addr, &buf);
                0
            }
            SYS_READLINKAT => {
                // /proc/self/exe → 宿主侧真实 ELF 路径（glibc _dl_get_origin 断言首字节为 '/'）
                let path = self.mem.read_cstr(a(1));
                let target = if path == "/proc/self/exe" {
                    std::env::current_exe()
                        .map(|p| p.to_string_lossy().into_owned())
                        .unwrap_or_else(|_| "/proc/self/exe".to_string())
                } else {
                    String::new()
                };
                if std::env::var("VELA_SYSTRACE").is_ok() {
                    std::eprintln!("READLINKAT path={} target={} ret", path, target);
                }
                if target.is_empty() {
                    ENOENT
                } else {
                    let n = (a(3) as usize).min(target.len());
                    self.mem.write_bytes(a(2), &target.as_bytes()[..n]);
                    n as i64
                }
            }
            SYS_GETCWD => {
                let s = b"/root\0";
                self.mem.write_bytes(a(0), s);
                a(0) as i64
            }
            _ => {
                eprintln!("[vela-kernel] unimplemented syscall {} at pc={:#x}", num, cpu.pc);
                EINVAL
            }
        }
        }
    }
}

fn rand_bytes() -> [u8; 16] {
    let mut b = [0u8; 16];
    unsafe { getrandom(b.as_mut_ptr(), 16, 0) };
    b
}

fn rand_bytes_n(n: usize) -> Vec<u8> {
    let mut b = vec![0u8; n];
    unsafe { getrandom(b.as_mut_ptr(), n, 0) };
    b
}
