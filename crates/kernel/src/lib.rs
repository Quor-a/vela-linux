//! Vela 用户态内核 —— 在进程内实现 Linux 系统调用语义。
//!
//! guest 程序的 UID 0（root）由本内核"演"出来：auxv 与 syscall 一律
//! 报告 UID/EUID/GID/EGID = 0。对外整个运行时只是宿主进程的普通内存，
//! 不向宿主内核索取任何特权。

use std::collections::HashMap;
use std::path::PathBuf;
use vela_cpu::GuestMem;

// ---------- aarch64 syscall 号 ----------
const SYS_GETDENTS64: u64 = 61;
const SYS_MKDIR: u64 = 34;
const SYS_MKDIRAT: u64 = 83;
const SYS_CHMOD: u64 = 90;
const SYS_FCHMOD: u64 = 132;
const SYS_FCHMODAT: u64 = 53; // aarch64 generic（x86=268）
const SYS_UTIMENSAT: u64 = 88;
const SYS_NANOSLEEP: u64 = 101;
const SYS_FSYNC: u64 = 74;
const SYS_SENDFILE: u64 = 187;
const SYS_TIMES: u64 = 43;
const SYS_UMASK: u64 = 166; // aarch64 generic umask=166（与 x86 poll 同号；aarch64 guest 无 poll 只有 ppoll=73）
const SYS_PPOLL: u64 = 270;
const SYS_GETCWD: u64 = 17;
const SYS_CHDIR: u64 = 49;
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
const SYS_KILL: u64 = 129;
const SIGCHLD: usize = 17;
const SYS_RT_SIGRETURN: u64 = 139;
const SYS_OPENAT: u64 = 56;
const SYS_CLOSE: u64 = 57;
const SYS_READ: u64 = 63;
const SYS_WRITE: u64 = 64;
const SYS_WRITEV: u64 = 66;
const SYS_READV: u64 = 65;
const SYS_LSEEK: u64 = 62;
const SYS_FACCESSAT: u64 = 48;
const SYS_FCNTL: u64 = 25;
const SYS_FUTEX: u64 = 98;
const SYS_DUP: u64 = 23;
const SYS_DUP3: u64 = 24;
const SYS_STATX: u64 = 292;
const SYS_MMAP: u64 = 222;
const SYS_MUNMAP: u64 = 215;
const SYS_MPROTECT: u64 = 226;
const SYS_MADVISE: u64 = 233;
const SYS_BRK: u64 = 214;
const SYS_PIPE2: u64 = 59;
const SYS_CLONE: u64 = 220;
const SYS_WAIT4: u64 = 260;
const SYS_CLONE3: u64 = 435;
const SYS_EXECVE: u64 = 221;
const SYS_PREAD64: u64 = 67;
const SYS_SENDFILE_A64: u64 = 71;
const SYS_PRCTL: u64 = 167;
const SYS_PRLIMIT64: u64 = 261;
const SYS_GETRANDOM: u64 = 278;
// 网络
const SYS_SOCKET: u64 = 198;
const SYS_SOCKETPAIR: u64 = 199;
const SYS_ACCEPT: u64 = 202;
const SYS_CONNECT: u64 = 203;
const SYS_BIND: u64 = 200;
const SYS_LISTEN: u64 = 201;
const SYS_ACCEPT4: u64 = 242;
const SYS_GETSOCKNAME: u64 = 204;
const SYS_GETPEERNAME: u64 = 205;
const SYS_SENDTO: u64 = 206;
const SYS_RECVFROM: u64 = 207;
const SYS_SETSOCKOPT: u64 = 208;
const SYS_GETSOCKOPT: u64 = 209;
const SYS_SHUTDOWN: u64 = 210;
const SYS_SENDMSG: u64 = 211;
const SYS_RECVMSG: u64 = 212;
const SYS_POLL_DUP: u64 = 23;
const SYS_PPOLL_DUP: u64 = 73;

// errno（Linux 值的负数形式作为返回值）
const EBADF: i64 = -9;
const EINVAL: i64 = -22;
const ENOENT: i64 = -2;
const ENOTTY: i64 = -25;
const ENOSYS: i64 = -38;

const PAGE: u64 = 4096;

// 解释器（动态链接器）固定加载基址，位于主程序 PIE 基址 0x4000_0000 之下。
pub const INTERP_BASE: u64 = 0x3f00_0000;

// 宿主 syscall 号：宿主是 x86_64 时 getdents64=217；宿主是 aarch64（Android）时=61。
#[cfg(target_arch = "x86_64")]
const HOST_GETDENTS64: i64 = 217;
#[cfg(target_arch = "aarch64")]
const HOST_GETDENTS64: i64 = 61;

extern "C" {
    fn write(fd: i32, buf: *const u8, count: usize) -> isize;
    fn read(fd: i32, buf: *mut u8, count: usize) -> isize;
    fn open(path: *const i8, flags: i32, ...) -> i32;
    fn close(fd: i32) -> i32;
    fn recvfrom(fd: i32, buf: *mut u8, len: usize, flags: i32, addr: *mut u8, addrlen: *mut u32) -> isize;
    fn sendto(fd: i32, buf: *const u8, len: usize, flags: i32, addr: *const u8, addrlen: u32) -> isize;
    fn dup2(oldfd: i32, newfd: i32) -> i32;
    fn lseek(fd: i32, off: i64, whence: i32) -> i64;
    fn isatty(fd: i32) -> i32;
    fn getrandom(buf: *mut u8, len: usize, flags: u32) -> isize;
    fn fstat(fd: i32, buf: *mut u8) -> i32;
    fn fcntl(fd: i32, cmd: i32, ...) -> i32;
    fn dup(oldfd: i32) -> i32;
    #[cfg(not(target_os = "android"))]
    fn __errno_location() -> *mut i32;
    #[cfg(target_os = "android")]
    fn __errno() -> *mut i32;
    fn syscall(num: std::ffi::c_long, ...) -> std::ffi::c_long;
    fn pipe(fds: *mut i32) -> i32;
    fn pread(fd: i32, buf: *mut u8, n: usize, off: i64) -> isize;
    fn mkdir(path: *const i8, mode: u32) -> i32;
    fn chmod(path: *const i8, mode: u32) -> i32;
    fn fchmod(fd: i32, mode: u32) -> i32;
    fn utime(path: *const i8, times: *const u8) -> i32;
    fn umask(m: u32) -> u32;
    fn unlink(p: *const i8) -> i32;
    fn rmdir(p: *const i8) -> i32;
    fn symlink(t: *const i8, p: *const i8) -> i32;
    fn link(a: *const i8, b: *const i8) -> i32;
    fn rename(a: *const i8, b: *const i8) -> i32;
    fn chown(p: *const i8, u: u32, g: u32) -> i32;
    fn mknod(p: *const i8, m: u32, dev: u64) -> i32;
    #[link_name = "utimensat"]
    fn utimensat_host(dfd: i32, buf: *const u8, flags: u32) -> i32;
    fn nanosleep(req: *const u8, rem: *mut u8) -> i32;
    fn fsync(fd: i32) -> i32;
    fn sendfile(out: i32, inp: i32, off: *mut i64, count: usize) -> isize;
}

fn want_in2() -> u16 { 0x1 }

fn cstr_lit(p: &str) -> *const i8 {
    // Rust 侧 C 字符串：把 &str 转为 NUL 结尾，生命周期内有效
    thread_local! { static CELL: std::cell::RefCell<Vec<u8>> = std::cell::RefCell::new(Vec::new()); }
    CELL.with(|c| { let mut c = c.borrow_mut(); c.clear(); c.extend_from_slice(p.as_bytes()); c.push(0); c.as_ptr() as *const i8 })
}

#[allow(unused)]
fn errno_ptr() -> *mut i32 {
    #[cfg(target_os = "android")]
    { unsafe { __errno() } }
    #[cfg(not(target_os = "android"))]
    { unsafe { errno_ptr() } }
}

fn ns_ret(r: isize) -> i64 {
    if r < 0 { -(unsafe { *errno_ptr() } as i64) } else { r as i64 }
}

/// 宿主 struct stat（x86_64 布局，144 字节）→ guest aarch64 布局（128 字节）。
/// 宿主本身是 aarch64（Android 上跑）时布局一致，直接透传。
#[cfg(target_arch = "x86_64")]
fn stat_host_to_guest(h: &[u8]) -> Vec<u8> {
    let ld = |o: usize| u64::from_le_bytes(h[o..o + 8].try_into().unwrap());
    let lw = |o: usize| u32::from_le_bytes(h[o..o + 4].try_into().unwrap());
    let mut b = vec![0u8; 128];
    b[0..8].copy_from_slice(&ld(0).to_le_bytes()); // st_dev
    b[8..16].copy_from_slice(&ld(8).to_le_bytes()); // st_ino
    b[16..20].copy_from_slice(&lw(24).to_le_bytes()); // st_mode（x86_64 在 24）
    b[20..24].copy_from_slice(&lw(16).to_le_bytes()); // st_nlink（x86_64 在 16）
    b[24..28].copy_from_slice(&lw(28).to_le_bytes()); // st_uid
    b[28..32].copy_from_slice(&lw(32).to_le_bytes()); // st_gid
    b[32..40].copy_from_slice(&ld(40).to_le_bytes()); // st_rdev
    b[48..56].copy_from_slice(&ld(48).to_le_bytes()); // st_size
    b[56..60].copy_from_slice(&lw(56).to_le_bytes()); // st_blksize
    b[64..72].copy_from_slice(&ld(64).to_le_bytes()); // st_blocks
    b[72..120].copy_from_slice(&h[72..120]); // atime/mtime/ctime 偏移一致
    b
}
/// 原生直调：在宿主 addr 处 MAP_FIXED 匿名 RWX 映射（仅 arm64 宿主有意义）
#[cfg(target_arch = "aarch64")]
fn host_mmap_rwx(addr: u64, len: u64) {
    const PROT_RWX: i32 = 7;
    const MAP_FIXED_PRIVATE_ANON: i32 = 0x10 | 0x02 | 0x20;
    let r = unsafe { libc_mmap(addr as *mut u8, len as usize, PROT_RWX, MAP_FIXED_PRIVATE_ANON, -1, 0) };
    if r as i64 == -1 {
        panic!("native mmap {:#x} len={:#x} failed", addr, len);
    }
}
#[cfg(not(target_arch = "aarch64"))]
fn host_mmap_rwx(_addr: u64, _len: u64) {}

#[cfg(target_arch = "aarch64")]
unsafe fn libc_mmap(addr: *mut u8, len: usize, prot: i32, flags: i32, fd: i32, off: i64) -> *mut u8 {
    // 直接走宿主 mmap(9)
    let ret = crate_syscall9(222, addr as u64, len as u64, prot as u64, flags as u64, fd as u64, off as u64, 0, 0);
    ret as *mut u8
}

/// 供 runtime 原生直调：宿主 mmap(9) 指定地址
#[cfg(target_arch = "aarch64")]
pub fn native_mmap_syscall(addr: u64, len: u64) -> u64 {
    const PROT_RWX: i64 = 7;
    const MAP_FIXED_PRIVATE_ANON: i64 = 0x10 | 0x02 | 0x20;
    let r = crate_syscall9(222, addr, len, PROT_RWX as u64, MAP_FIXED_PRIVATE_ANON as u64, (-1i64) as u64, 0, 0, 0);
    if r < 0 { 0 } else { r as u64 }
}

#[cfg(not(target_arch = "aarch64"))]
pub fn native_mmap_syscall(_addr: u64, _len: u64) -> u64 { 0 }

#[cfg(target_arch = "aarch64")]
fn crate_syscall9(n: u64, a0: u64, a1: u64, a2: u64, a3: u64, a4: u64, a5: u64, a6: u64, a7: u64) -> i64 {
    let ret: i64;
    unsafe { std::arch::asm!(
        "svc #0",
        in("x8") n, inlateout("x0") a0 => ret,
        in("x1") a1, in("x2") a2, in("x3") a3, in("x4") a4, in("x5") a5, in("x6") a6, in("x7") a7,
        options(nostack)
    ); }
    ret
}

#[cfg(target_arch = "aarch64")]
fn stat_host_to_guest(h: &[u8]) -> Vec<u8> {
    h[..128].to_vec()
}

/// guest 物理内存：稀疏分页 —— 只为实际用到的 4KB 页分配宿主内存，
/// guest 的 64 位 VA 空间可以很大而宿主内存占用很小。
#[derive(Clone)]
pub struct Memory {
    pages: std::collections::HashMap<u64, Box<[u8; PAGE as usize]>>,
    /// 页保护注册表：页号 -> P/R=1 W=2 X=4（缺失 = 未映射）
    prot: std::collections::HashMap<u64, u8>,
    /// 待取走的访存故障地址
    fault: std::cell::Cell<Option<u64>>,
    /// 栈顶（栈窗口内自动按 rw 缺页增长）
    pub stack_top: u64,
    /// 原生直调模式：guest VA == 宿主 VA 的映射区（guest_base, host_ptr, len），按 base 升序
    pub native: Vec<(u64, u64, u64)>,
    /// 读快路径页缓存：(页号, 页宿主指针)。prot/pages 变更时必须 invalidate。
    pub rcache: std::cell::Cell<(u64, *const u8)>,
    /// 写快路径页缓存：页号 -> 页宿主指针
    pub wcache: std::cell::RefCell<(u64, *mut u8)>,
}

// 热路径环境开关缓存（write_bytes/read_bytes 每指令调用，env::var 加锁太贵）
fn envflag(name: &str) -> bool {
    use std::sync::OnceLock;
    static CACHE: OnceLock<std::collections::HashMap<String, bool>> = OnceLock::new();
    CACHE.get_or_init(|| std::env::vars().map(|(k, v)| (k, !v.is_empty() || true)).collect()).get(name).copied().unwrap_or(false)
}
fn envval(name: &str) -> Option<String> {
    use std::sync::OnceLock;
    static CACHE: OnceLock<std::collections::HashMap<String, String>> = OnceLock::new();
    CACHE.get_or_init(|| std::env::vars().collect()).get(name).cloned()
}
impl Memory {
    pub fn new(_base: u64, _size: u64) -> Self {
        Memory { pages: std::collections::HashMap::new(), prot: std::collections::HashMap::new(), fault: std::cell::Cell::new(None), stack_top: 0, native: Vec::new(), rcache: std::cell::Cell::new((u64::MAX, std::ptr::null())), wcache: std::cell::RefCell::new((u64::MAX, std::ptr::null_mut())) }
    }
    /// 注册一段映射（内容不变；新页为全零）
    pub fn map(&mut self, addr: u64, len: u64, prot: u8) {
        let start = addr & !(PAGE - 1);
        let end = (addr + len + PAGE - 1) & !(PAGE - 1);
        self.native_ensure(start, end);
        let mut i = start;
        while i < end { self.prot.insert(i / PAGE, prot); i += PAGE; }
    }
    pub fn unmap(&mut self, addr: u64, len: u64) {
        let start = addr & !(PAGE - 1);
        let end = (addr + len + PAGE - 1) & !(PAGE - 1);
        let mut i = start;
        while i < end { let idx = i / PAGE; self.prot.remove(&idx); self.pages.remove(&idx); i += PAGE; }
        self.rcache.set((u64::MAX, std::ptr::null()));
        *self.wcache.borrow_mut() = (u64::MAX, std::ptr::null_mut());
    }
    pub fn mprotect(&mut self, addr: u64, len: u64, prot: u8) {
        self.rcache.set((u64::MAX, std::ptr::null()));
        *self.wcache.borrow_mut() = (u64::MAX, std::ptr::null_mut());
        let start = addr & !(PAGE - 1);
        let end = (addr + len + PAGE - 1) & !(PAGE - 1);
        let mut i = start;
        while i < end { if let Some(p) = self.prot.get_mut(&(i / PAGE)) { *p = prot; } i += PAGE; }
    }
    /// 访问合法性检查：返回故障地址或 None。栈窗口（stack_top 下 8MB）自动按 rw。
    fn check(&self, addr: u64, len: usize, write: bool) -> Option<u64> {
        if len == 0 { return None; }
        let mut i = addr & !(PAGE - 1);
        let end = addr + len as u64 - 1;
        let stack_lo = self.stack_top.saturating_sub(8 << 20);
        while i <= end {
            let idx = i / PAGE;
            let p = match self.prot.get(&idx) {
                Some(p) => *p,
                None => {
                    // 栈自动增长窗口
                    if self.stack_top != 0 && i >= (stack_lo & !(PAGE - 1)) && i <= self.stack_top + PAGE {
                        i += PAGE; continue;
                    }
                    return Some(i);
                }
            };
            if p == 0 || (write && p & 2 == 0) || (!write && p & 1 == 0) {
                return Some(i);
            }
            i += PAGE;
        }
        None
    }
    // ---------- 原生直调后端（guest VA == host VA） ----------
    /// 注册一段 guest==host 的映射区
    pub fn attach_native(&mut self, guest_base: u64, host_ptr: u64, len: u64) {
        self.native.push((guest_base, host_ptr, len));
        self.native.sort_by_key(|r| r.0);
    }
    /// 取指快路径：返回该页的宿主指针（页已映射且可读时）。跨页由调用方处理。
    pub fn page_ro(&self, idx: u64) -> Option<*const u8> {
        if !self.native.is_empty() {
            for &(b, h, l) in &self.native {
                if idx * PAGE >= b && idx * PAGE < b + l {
                    return Some((h + (idx * PAGE - b)) as *const u8);
                }
            }
        }
        self.pages.get(&idx).map(|p| p.as_ptr())
    }
    /// guest 地址 -> 宿主地址
    pub fn native_xlate(&self, addr: u64) -> Option<u64> {
        for &(b, h, l) in &self.native {
            if addr >= b && addr < b + l { return Some(h + (addr - b)); }
        }
        None
    }
    /// 在 native 区内映射一段（宿主 mmap RWX @ 同一地址；已覆盖部分不动）
    fn native_ensure(&mut self, start: u64, end: u64) {
        if self.native.is_empty() { return; }
        let mut a = start;
        while a < end {
            let covered = self.native.iter().any(|&(b, _h, l)| a >= b && a < b + l);
            if !covered {
                // 从 a 起找到连续未覆盖段
                let mut e = a + PAGE;
                while e < end && !self.native.iter().any(|&(b, _h, l)| e < b + l && e >= b) {
                    e += PAGE;
                }
                host_mmap_rwx(a, e - a);
                self.native.push((a, a, e - a));
                self.native.sort_by_key(|r| r.0);
                a = e;
            } else { a += PAGE; }
        }
    }
    /// 内核权威写：绕过权限检查（加载器/mmap 预读写代码段等）
    pub fn write_raw(&mut self, addr: u64, buf: &[u8]) {
        if std::env::var("VELA_SYSTRACE").is_ok() {
            std::eprintln!("[wraw] dst={:#x} len={:#x} head={:02x?}", addr, buf.len(), &buf[..buf.len().min(8)]);
        }
        if std::env::var("VELA_WPROBE").is_ok() {
            let start = addr & !(PAGE - 1);
            let mut a = start;
            while a < addr + buf.len() as u64 {
                for pa in [0x7efd1f140u64, 0x7efd1c008u64] {
                    if a <= pa && pa + 8 <= a + PAGE {
                        std::eprintln!("[WPRAW] dst={:#x} len={:#x} head={:02x?}", addr, buf.len(), &buf[..buf.len().min(8)]);
                    }
                }
                a += PAGE;
            }
        }
        if !self.native.is_empty() {
            if let (Some(h0), Some(h1)) = (self.native_xlate(addr), self.native_xlate(addr + buf.len() as u64 - 1)) {
                if h1 - h0 == buf.len() as u64 - 1 {
                    unsafe { std::ptr::copy_nonoverlapping(buf.as_ptr(), h0 as *mut u8, buf.len()); }
                    return;
                }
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
    /// CPU 侧取故障
    pub fn take_fault(&mut self) -> Option<u64> { self.fault.replace(None) }
    /// 供原生直调：拍平内存页（页地址, 内容）
    pub fn dump_pages(&self) -> Vec<(u64, Vec<u8>)> {
        self.pages.iter().map(|(&idx, p)| (idx * PAGE, p.to_vec())).collect()
    }

    fn page_mut(&mut self, idx: u64) -> &mut [u8; PAGE as usize] {
        self.pages.entry(idx).or_insert_with(|| Box::new([0u8; PAGE as usize]))
    }
    fn page(&self, idx: u64) -> Option<&[u8; PAGE as usize]> {
        self.pages.get(&idx).map(|p| &**p)
    }
    /// 探针辅助

fn off8_ok(addr: u64, len: usize, pa: u64) -> bool { addr <= pa && pa + 8 <= addr + len as u64 && (pa - addr) as usize + 8 <= len }
    /// 跨页安全读（写入调用方缓冲，避免每指令分配）
    pub fn read_into(&self, addr: u64, out: &mut [u8]) {
        let len = out.len();
        if !self.native.is_empty() {
            if let (Some(h0), Some(h1)) = (self.native_xlate(addr), self.native_xlate(addr + len as u64 - 1)) {
                if h1 - h0 == len as u64 - 1 {
                    unsafe { std::ptr::copy_nonoverlapping(h0 as *const u8, out.as_mut_ptr(), len); }
                    return;
                }
            }
        }
        // 读快路径：整段落在单个缓存/已映射页内直接拷贝
        if addr + len as u64 <= (addr / PAGE) * PAGE + PAGE {
            let idx = addr / PAGE;
            let (cidx, cptr) = self.rcache.get();
            if cidx == idx && !cptr.is_null() {
                let off = (addr - idx * PAGE) as usize;
                unsafe { std::ptr::copy_nonoverlapping(cptr.add(off), out.as_mut_ptr(), len); }
                return;
            }
            if let Some(p) = self.pages.get(&idx) {
                self.rcache.set((idx, p.as_ptr() as *const u8));
                let off = (addr - idx * PAGE) as usize;
                unsafe { std::ptr::copy_nonoverlapping(p.as_ptr().add(off), out.as_mut_ptr(), len); }
                return;
            }
        }
        if let Some(a) = self.check(addr, len, false) { self.fault.set(Some(a)); }
        let mut done = 0usize;
        while done < len {
            let a = addr + done as u64;
            let in_page = (a & (PAGE - 1)) as usize;
            let n = ((PAGE as usize) - in_page).min(len - done);
            let idx = a / PAGE;
            match self.pages.get(&idx).map(|p| &**p) {
                Some(p) => out[done..done + n].copy_from_slice(&p[in_page..in_page + n]),
                None => {}
            }
            done += n;
        }
    }
    /// 跨页安全读
    pub fn read_bytes(&self, addr: u64, len: usize) -> Vec<u8> {
        if let Some(a) = self.check(addr, len, false) { self.fault.set(Some(a)); }
        let mut out = vec![0u8; len];
        if !self.native.is_empty() {
            if let (Some(h0), Some(h1)) = (self.native_xlate(addr), self.native_xlate(addr + len as u64 - 1)) {
                if h1 - h0 == len as u64 - 1 {
                    unsafe { std::ptr::copy_nonoverlapping(h0 as *const u8, out.as_mut_ptr(), len); }
                    return out;
                }
            }
        }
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
        if envflag("VELA_RPROBE") {
            for pa in [0x7efd1f140u64, 0x7efd1c008u64] {
                if addr <= pa && addr + len as u64 > pa && Self::off8_ok(addr, len, pa) {
                    let off = (pa - addr) as usize;
                    let mut t = [0u8; 8];
                    t.copy_from_slice(&out[off..off+8]);
                    let v = u64::from_le_bytes(t);
                    if v != 0 {
                        std::eprintln!("[RP] addr={:#x} v={:#x}", pa, v);
                    }
                }
            }
        }
        out
    }
    /// 跨页安全写
    #[track_caller]
    pub fn write_bytes(&mut self, addr: u64, buf: &[u8]) {
        if envflag("VELA_WMEM") && addr >= 0x7efc00000 && addr < 0x7efe00000 {
            std::eprintln!("[KWR] addr={:#x} len={} head={:02x?} site={}", addr, buf.len(), &buf[..buf.len().min(8)], std::panic::Location::caller());
        }
        if envflag("VELA_WATCH") {
            let watch = envval("VELA_WATCH");
            if let Some(w) = &watch {
                let mut it = w.split(':');
                let ws: u64 = it.next().and_then(|v| u64::from_str_radix(v.trim_start_matches("0x"), 16).ok()).unwrap_or(0);
                let we: u64 = it.next().and_then(|v| u64::from_str_radix(v.trim_start_matches("0x"), 16).ok()).unwrap_or(0);
                if addr >= ws && addr + (buf.len() as u64) <= we {
                    std::eprintln!("WATCH write addr={:#x} len={} buf={:02x?} step={} pc={:#x}", addr, buf.len(), &buf[..buf.len().min(16)], vela_cpu::STEP.load(std::sync::atomic::Ordering::Relaxed), vela_cpu::PC.load(std::sync::atomic::Ordering::Relaxed));
                }
            }
        }
        if envflag("VELA_WATCHV") {
            if let Some(wv) = envval("VELA_WATCHV") {
                if let Ok(mut val) = u64::from_str_radix(wv.trim_start_matches("0x"), 16) {
                    let mut b = [0u8; 8];
                    let n = buf.len().min(8);
                    // 值匹配：取 buf 尾部 8 字节（LE 存储时低地址在前），尝试两种对齐
                    for off in 0..n.max(1) {
                        if n == 8 {
                            b.copy_from_slice(&buf[..8]);
                            let v = u64::from_le_bytes(b);
                            if v == val {
                                std::eprintln!("WATCHV write addr={:#x} val={val:#x} step={} pc={:#x}", addr, vela_cpu::STEP.load(std::sync::atomic::Ordering::Relaxed), vela_cpu::PC.load(std::sync::atomic::Ordering::Relaxed));
                            }
                        }
                        break;
                    }
                }
            }
        }
        if !self.native.is_empty() {
            if let (Some(h0), Some(h1)) = (self.native_xlate(addr), self.native_xlate(addr + buf.len() as u64 - 1)) {
                if h1 - h0 == buf.len() as u64 - 1 {
                    unsafe { std::ptr::copy_nonoverlapping(buf.as_ptr(), h0 as *mut u8, buf.len()); }
                    return;
                }
            }
        }
        // 写快路径：整段落在单个页（缓存或已映射）内直接拷贝
        if addr + buf.len() as u64 <= (addr / PAGE) * PAGE + PAGE {
            let idx = addr / PAGE;
            {
                let (cidx, cptr) = *self.wcache.borrow();
                if cidx == idx && !cptr.is_null() {
                    let off = (addr - idx * PAGE) as usize;
                    unsafe { std::ptr::copy_nonoverlapping(buf.as_ptr(), cptr.add(off), buf.len()); }
                    return;
                }
            }
            if let Some(p) = self.pages.get_mut(&idx) {
                let ptr = p.as_mut_ptr();
                *self.wcache.borrow_mut() = (idx, ptr);
                let off = (addr - idx * PAGE) as usize;
                unsafe { std::ptr::copy_nonoverlapping(buf.as_ptr(), ptr.add(off), buf.len()); }
                return;
            }
        }
        if let Some(a) = self.check(addr, buf.len(), true) {
            if envflag("VELA_WMEM") {
                let prot = self.prot.get(&(a / PAGE)).copied();
                std::eprintln!("[WDROP] addr={:#x} fault={:#x} prot={:?}", addr, a, prot);
            }
            self.fault.set(Some(a)); return;
        }
        let mut done = 0usize;
        while done < buf.len() {
            let a = addr + done as u64;
            let in_page = (a & (PAGE - 1)) as usize;
            let n = ((PAGE as usize) - in_page).min(buf.len() - done);
            let idx = a / PAGE;
            let pg = self.page_mut(idx);
            if envflag("VELA_WPROBE") {
                let base = idx * PAGE;
                for pa in [0x7efd1f140u64, 0x7efd1c008u64] {
                    if base <= pa && pa + 8 <= base + PAGE {
                        let off = (pa - base) as usize;
                        let mut t = [0u8; 8];
                        let lo = off.max(in_page);
                        let hi = (off + 8).min(in_page + n);
                        if hi > lo { t[..hi - lo].copy_from_slice(&pg[lo..hi]); }
                        let pre = t;
                        let mut post = [0u8; 8];
                        for i in 0..8 {
                            let ga = pa + i as u64;
                            if ga >= addr && ga < addr + buf.len() as u64 {
                                post[i] = buf[(ga - addr) as usize];
                            } else { post[i] = t[i]; }
                        }
                        let vpre = u64::from_le_bytes(pre);
                        let vpost = u64::from_le_bytes(post);
                        if vpre != 0 || vpost != 0 {
                            std::eprintln!("[WP] addr={:#x} pre={:#x} post={:#x}", pa, vpre, vpost);
                        }
                    }
                }
            }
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
    fn take_fault(&mut self) -> Option<u64> { Memory::take_fault(self) }
    fn read(&self, addr: u64, buf: &mut [u8]) {
        self.read_into(addr, buf);
    }
    fn page_ro(&self, idx: u64) -> Option<*const u8> {
        Memory::page_ro(self, idx)
    }
    fn write(&mut self, addr: u64, buf: &[u8]) {
        self.write_bytes(addr, buf);
    }
}

/// 加载 ELF（静态或动态 PIE）到内存。force_base 指定加载基址（供动态链接器用）。
/// 返回 (入口点, brk 起点, phdr va, phnum, phentsize, PT_INTERP 路径)。
pub fn load_elf(mem: &mut Memory, elf: &[u8], force_base: Option<u64>) -> (u64, u64, u64, u64, u64, Option<String>) {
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

    let load_base: u64 = force_base.unwrap_or(if e_type == 3 { 0x4000_0000 } else { 0 }); // PIE 基址
    let mut max_end = 0u64;
    let mut phdr_vaddr = 0u64;
    let mut interp_path: Option<String> = None;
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
            let pf = rd32(ph + 4); // p_flags: X=1 W=2 R=4
            let pr = (if pf & 4 != 0 {1u8} else {0}) | (if pf & 2 != 0 {2u8} else {0}) | (if pf & 1 != 0 {4u8} else {0});
            if std::env::var("VELA_SYSTRACE").is_ok() {
                std::eprintln!("[load] seg base={:#x} dst={:#x} off={:#x} filesz={:#x} memsz={:#x} prot={:#x}", load_base, dst, p_offset, p_filesz, p_memsz, pr);
            }
            mem.map(dst, p_memsz, pr);
            mem.write_raw(dst, &elf[p_offset as usize..(p_offset + p_filesz) as usize]);
            if std::env::var("VELA_SYSTRACE").is_ok() {
                let back = mem.read_bytes(dst + 0x870, 8);
                std::eprintln!("[load] verify dst+870={:02x?}", &back[..8]);
            }
            max_end = max_end.max(dst + p_memsz);
            // AT_PHDR：找包含 e_phoff 的 LOAD 段，按 vaddr-off 差值换算（bionic 静态 ELF
            // 的 phdr 在第一个 LOAD 内但 e_phoff 是文件偏移——直接用 load_base+e_phoff
            // 会把 0x40 当虚拟地址，__bionic_get_tls_segment 拿到坏指针 segv）
            if phdr_vaddr == 0 && p_offset <= e_phoff as u64 && (e_phoff as u64) < p_offset + p_filesz {
                phdr_vaddr = dst + (e_phoff as u64 - p_offset);
            }
        } else if p_type == 4 {
            // PT_NOTE
        } else if p_type == 0x6474e551 || p_type == 0x6474e550 {
            // GNU_STACK / GNU_EH_FRAME
        }
        if p_type == 3 {
            // PT_INTERP：记录动态链接器路径（guest 视角路径，如 /lib/ld-musl-aarch64.so.1）
            let s = &elf[p_offset as usize..(p_offset + p_filesz) as usize];
            interp_path = Some(String::from_utf8_lossy(s).trim_end_matches('\0').to_string());
        }
    }
    // AT_PHDR：phdr_vaddr 已按 LOAD 段换算到含 e_phoff 的虚拟地址（勿再加 e_phoff，
    // 双加会让 AT_PHDR 偏 0x40 → vsh/__bionic_get_tls_segment 崩）；兜底退回 load_base + e_phoff
    let phdr_va = if phdr_vaddr != 0 { phdr_vaddr } else { load_base + e_phoff as u64 };
    (load_base + e_entry, max_end, phdr_va, e_phnum as u64, e_phentsize as u64, interp_path)
}

/// 进程镜像：内存 + CPU 运行所需的一切。
pub struct Process {
    pub mem: Memory,
    pub entry: u64,
    pub stack_top: u64,
    brk: u64,
    mmap_top: u64,
    /// VMA 记录 (start, end)（页对齐，升序）：mmap 分配避让 + MAP_FIXED_NOREPLACE 检查
    vmas: Vec<(u64, u64)>,
    fds: HashMap<i32, u32>, // 宿主 fd -> 引用计数（fork 共享宿主 fd，归零才 close）
    pub fdmap: HashMap<i32, i32>, // guest fd -> 宿主 fd（dup/重定向语义）
    last_gfd: Option<i32>,
    pub force_eof: bool,
    pub nb_fds: std::collections::HashSet<i32>,
    /// 记录按 O_NONBLOCK 创建的 socket fd（沙箱强制阻塞，kernel 模拟 EAGAIN）
    pipes: std::collections::HashSet<i32>, // O_NONBLOCK 管道（EAGAIN 时让出）
    /// 已注册信号处理函数地址（0 = 默认行为）
    sigactions: [u64; 65],
    restorers: [u64; 65], // 已跟踪 fd（0/1/2 直通）
    root: PathBuf,         // rootfs 根目录（guest / 的宿主映射）
    cwd: String,           // guest 当前目录（rootfs 内路径）
    /// /proc/self/exe 应返回的宿主路径（对齐 qemu-user 行为：guest 二进制的宿主绝对路径）
    exe_host_path: String,
    /// 子进程保存的宿主 fd0/1/2 快照（退出时恢复，防重定向泄漏到父进程）
    child_saved_fds: Option<[i32; 3]>,
    /// 进程已退出（防再次调度）
    pub dead: bool,
    pub pid: u64,
    children: Vec<u64>,    // 本进程的子进程 pid
    shared: std::sync::Arc<std::sync::Mutex<ProcShared>>,
    /// fork 产生的待运行子进程（运行时取走）
    pub fork_pending: Vec<(Process, ForkSnap)>,
    /// CLONE_VM 线程（同进程内多 Cpu，共享内存）
    pub thread_pending: Vec<ThreadSpawn>,
    live_threads: Vec<u64>,
    next_tid: u64,
    futexes: HashMap<u64, Vec<u64>>,
    futex_woken: Vec<u64>,
    cleartid: HashMap<u64, u64>,
}

/// 多进程共享状态：pid 分配 + 各进程退出码
pub struct ProcShared {
    next_pid: u64,
    exits: HashMap<u64, i64>,
    /// 待投递信号（pid -> 信号号列表）；接收进程在 syscall 边界轮询
    sigq: HashMap<u64, Vec<usize>>,
    /// pid -> 父 pid
    ppid: HashMap<u64, u64>,
    host_refs: HashMap<i32, u32>,
}

/// CLONE_VM 线程的 CPU 快照（共享内存，同 Process 多 Cpu）
#[derive(Clone)]
pub struct ThreadSpawn {
    pub tid: u64,
    pub snap: ForkSnap,
}

/// fork 时父进程 CPU 快照（子进程从 svc+4 继续，x0=0）
#[derive(Clone)]
pub struct ForkSnap {
    pub x: [u64; 31],
    pub sp: u64,
    pub pc: u64,
    pub n: bool, pub z: bool, pub c: bool, pub v: bool,
    pub q: [[u64; 2]; 32],
    pub tpidr: u64,
}

pub const STACK_TOP: u64 = 0x0000_0007_ffff_0000;
pub const MMAP_TOP: u64 = 0x0000_0007_f000_0000;
pub const MEM_BASE: u64 = 0x4000_0000;
pub const MEM_SIZE: u64 = 0x0000_0004_0000_0000; // 1GB guest VA 空间

impl Process {
    pub fn spawn(elf: &[u8], argv: &[String], envp: &[String]) -> Self {
        Self::spawn_root(elf, argv, envp, &PathBuf::from("/"))
    }

    /// 带 rootfs 的 spawn：guest 绝对路径全部重定向到 root 目录下（跑发行版用）。
    pub fn spawn_root(elf: &[u8], argv: &[String], envp: &[String], root: &PathBuf) -> Self {
        let mut mem = Memory::new(MEM_BASE, MEM_SIZE);
        let (mut entry, brk_start, phdr_addr, phnum, phentsize, interp) = load_elf(&mut mem, elf, None);
        // 动态链接：把解释器（musl: ld-musl=libc 本体；glibc: ld-linux）装进内存，
        // 入口改为解释器入口，auxv 把主程序 phdr 交给它。
        let mut at_base = 0u64;
        let mut at_entry = entry;
        if let Some(ip) = interp {
            if std::env::var("VELA_NETTRACE").is_ok() { std::eprintln!("[interp] {}", ip); }
            let host_ip = if ip.starts_with('/') {
                format!("{}{}", root.display(), ip)
            } else {
                format!("{}/{}", root.display(), ip)
            };
            let ibytes = match std::fs::read(&host_ip) {
                Ok(b) => {
                    // 守卫：解释器必须是 aarch64 ELF（防止宿主 x86-64 载入器被路径直通误读）
                    if b.len() >= 20 && b[0..4] == [0x7f, b'E', b'L', b'F']
                        && u16::from_le_bytes([b[18], b[19]]) != 0xB7 {
                        panic!("interpreter {} is not aarch64 ELF (e_machine={:#x})", ip,
                            u16::from_le_bytes([b[18], b[19]]));
                    }
                    b
                }
                Err(_) => {
                    // 解释器读不到（如直通误入 Android bionic）：按静态执行回退，
                    // 不 panic —— ld.so 缺失时 glibc 动态程序反正跑不了
                    eprintln!("[vela] interpreter {} unreadable, running as static", host_ip);
                    Vec::new()
                }
            };
            if !ibytes.is_empty() {
            let (ie, _, _, _, _, _) = load_elf(&mut mem, &ibytes, Some(INTERP_BASE));
            at_base = INTERP_BASE;
            at_entry = entry;
            entry = ie;
            }
        }

        // 构造栈：argv/envp/auxv
        let mut top = STACK_TOP;
        mem.stack_top = STACK_TOP;
        mem.map(STACK_TOP - (4 << 20), (4 << 20) + PAGE, 3); // 初始栈 4MB+哨兵页（防栈顶越界读）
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
            (7, at_base),             // AT_BASE
            (8, 0),                   // AT_FLAGS
            (9, at_entry),            // AT_ENTRY
            (11, 0),                  // AT_UID
            (12, 0),                  // AT_EUID
            (13, 0),                  // AT_GID
            (14, 0),                  // AT_EGID
            (15, 0),                  // AT_HWCAP? 实际 hwcap 编号是 16
            // 只宣称 vela CPU 引擎真正实现的特性（Appine 交集法）：
            // fp(1<<0) asimd(1<<1) atomics/LSE(1<<8)。注意 bit22=HWCAP_SVE 绝不能设
            (16, 0x0000_0103),        // AT_HWCAP
            // MOPS(1<<27)：SETP/CPY 已按规范实现
            (26, 0x0800_0000),        // AT_HWCAP2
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
            // 对齐 qemu-user：getcwd 返回宿主 cwd（qemu-user 无 chroot，相对路径按宿主 cwd 解析）
            cwd: std::env::current_dir().map(|d| d.to_string_lossy().into_owned()).unwrap_or_else(|_| "/".to_string()),
            child_saved_fds: None,
            dead: false,
            brk: (brk_start + PAGE - 1) & !(PAGE - 1),
            mmap_top: MMAP_TOP,
            vmas: Vec::new(),
            nb_fds: std::collections::HashSet::new(),
            fds: HashMap::new(),
            fdmap: { let mut m = HashMap::new(); for i in 0..3 { m.insert(i, i); } m },
            last_gfd: None,
            force_eof: false,
            pipes: std::collections::HashSet::new(),
            pid: 1,
            children: Vec::new(),
            shared: std::sync::Arc::new(std::sync::Mutex::new(ProcShared {
                next_pid: 2, exits: HashMap::new(), sigq: HashMap::new(), ppid: HashMap::from([(1, 0)]), host_refs: HashMap::new(),
            })),
            fork_pending: Vec::new(),
            thread_pending: Vec::new(),
            live_threads: vec![1],
            next_tid: 2,
            futexes: HashMap::new(),
            futex_woken: Vec::new(),
            cleartid: HashMap::new(),
            sigactions: [0u64; 65],
            restorers: [0u64; 65],
            root: root.clone(),
            exe_host_path: {
                // 对齐 qemu-user：/proc/self/exe = guest 二进制的宿主绝对路径
                let a0 = argv.first().cloned().unwrap_or_default();
                if a0.starts_with('/') {
                    format!("{}{}", root.display(), a0)
                } else {
                    std::env::current_dir().map(|d| format!("{}/{}", d.display(), a0)).unwrap_or(a0)
                }
            },
        }
    }

    /// 同步投递信号：栈上构造 ucontext，跳到 handler，返回地址设为 restorer。
    fn deliver_signal(&mut self, cpu: &mut vela_cpu::Cpu, sig: usize, handler: u64, restorer: u64, resume: u64) {
        // rt_sigframe：guest 栈上留 ucontext；uc_mcontext 布局：
        // off 40: mcontext 起点；48..296: x0..x30；296: sp；304: pc；312: pstate
        let sp = (cpu.sp - 512) & !15u64;
        let mut ctx = [0u8; 512];
        let put = |off: usize, v: u64, ctx: &mut [u8; 512]| ctx[off..off + 8].copy_from_slice(&v.to_le_bytes());
        for (i, r) in cpu.x.iter().enumerate() {
            put(48 + i * 8, *r, &mut ctx);
        }
        put(296, cpu.sp, &mut ctx);
        put(304, resume, &mut ctx); // 恢复点：边界投递=svc 本身（重启语义），tgkill=svc+4
        put(312, 0x10, &mut ctx); // pstate: SP_EL0
        self.mem.write_bytes(sp, &ctx);
        cpu.sp = sp;
        cpu.x[0] = sig as u64;
        cpu.x[1] = 0;                 // siginfo（未用 SA_SIGINFO 时可忽略）
        cpu.x[2] = sp;                // ucontext 指针
        // 无 SA_RESTORER 时（arm64 glibc 默认）：合成蹦床 mov x8,#139; svc 0 → rt_sigreturn
        cpu.x[30] = if restorer != 0 {
            restorer
        } else {
            // 专用蹦床页：独立保留 VA，避开 PIE 加载基址 0x40000000 与 INTERP_BASE 0x3f000000
            const TRAMP: u64 = 0x3000_0000;
            const CODE: [u8; 8] = [0x68, 0x11, 0x80, 0xd2, 0x01, 0x00, 0x00, 0xd4]; // movz x8,#139; svc 0
            self.mem.map(TRAMP, 4096, 5); // R+X
            self.mem.write_raw(TRAMP, &CODE);
            TRAMP
        };
        cpu.pc = handler;
    }

    /// rt_sigreturn：从栈上 ucontext 恢复寄存器。
    fn sigreturn(&mut self, cpu: &mut vela_cpu::Cpu) -> i64 {
        let sp = cpu.sp;
        let ctx = self.mem.read_bytes(sp, 512);
        let get = |off: usize| u64::from_le_bytes(ctx[off..off + 8].try_into().unwrap());
        for i in 0..31 {
            cpu.x[i] = get(48 + i * 8);
        }
        cpu.sp = get(296);
        cpu.pc = get(304);
        0
    }

    /// guest 路径 → 宿主路径（rootfs 重定向；相对路径锚定 rootfs）。
    /// aarch64 与 x86-64 宿主的 O_* 位不同，翻译后才能传给宿主 open
    fn host_flags(f: u64) -> u32 {
        // aarch64: O_DIRECTORY=0x4000 O_NOFOLLOW=0x8000 O_DIRECT=0x10000
        // x86-64:  O_DIRECT=0x4000 O_DIRECTORY=0x10000 O_NOFOLLOW=0x20000
        let mut h = f & !(0x4000 | 0x8000 | 0x10000);
        if f & 0x4000 != 0 { h |= 0x10000; }        // O_DIRECTORY
        if f & 0x8000 != 0 { h |= 0x20000; }        // O_NOFOLLOW
        if f & 0x10000 != 0 { h |= 0x4000; }        // O_DIRECT
        h as u32
    }
    fn host_path_str(&self, gaddr: u64) -> String {
        let g = self.mem.read_cstr(gaddr);
        self.host_path(&g)
    }

    fn host_path(&self, guest: &str) -> String {
        let mut p = if guest.starts_with('/') {
            format!("{}{}", self.root.display(), guest)
        } else {
            format!("{}/{}", self.root.display(), guest)
        };
        // qemu-user 语义对齐：绝对路径在 rootfs 内不存在、但宿主同名路径存在时直通宿主
        //（qemu-user 无 chroot：guest 绝对路径直接命中宿主 FS；仅 -L 前缀重定向库搜索）
        // 守卫：仅当宿主目标是 aarch64 ELF 或目录时直通，防止误入宿主 x86-64 二进制
        // Android 宿主系统目录一律不直通：/system 等下的 bionic ELF 也是 aarch64，
        // 直通会让 guest 命中宿主二进制（curl→/system/bin/curl，解释器 linker64 崩溃）
        const HOST_DENY: [&str; 7] =
            ["/system", "/vendor", "/product", "/apex", "/data", "/odm", "/linkerconfig"];
        if guest.starts_with('/') && !std::path::Path::new(&p).exists()
            && !HOST_DENY.iter().any(|d| guest == *d || guest.starts_with(&format!("{}/", d))) {
            let hp = std::path::Path::new(guest);
            if hp.exists() {
                let ok = if hp.is_dir() {
                    // 目录直通：realpath/stat 链需要中间目录存在（qemu-user 全宿主 FS 可见）
                    true
                } else {
                    // 只读前 20 字节判 ELF magic —— 不能用 fs::read：/dev/urandom 等设备
                    // 永不 EOF，会无限阻塞（ukernel faccessat(/dev/urandom) 卡死根因）
                    use std::io::Read;
                    std::fs::File::open(hp).ok().and_then(|mut f| {
                        let mut b = vec![0u8; 20];
                        let mut n = 0;
                        loop {
                            if n >= 20 { break; }
                            match f.read(&mut b[n..]) {
                                Ok(0) => break,
                                Ok(k) => n += k,
                                Err(_) => break,
                            }
                        }
                        b.truncate(n);
                        Some(b)
                    })
                    .filter(|b| b.len() >= 20 && b[0..4] == [0x7f, b'E', b'L', b'F'])
                    .map(|b| u16::from_le_bytes([b[18], b[19]]))
                    .map(|m| m == 0xB7) // EM_AARCH64
                    .unwrap_or(false)
                };
                if ok { return guest.to_string(); }
            }
        }
        // rootfs 内解析符号链接；绝对链接目标重新加 rootfs 前缀，防止逃逸到宿主
        for _ in 0..16 {
            let md = match std::fs::symlink_metadata(&p) { Ok(m) => m, Err(_) => break };
            if !md.file_type().is_symlink() { break; }
            let t = match std::fs::read_link(&p) { Ok(t) => t, Err(_) => break };
            let t = t.to_string_lossy().into_owned();
            p = if t.starts_with('/') {
                format!("{}{}", self.root.display(), t)
            } else {
                let dir = std::path::Path::new(&p).parent().map(|d| d.to_path_buf()).unwrap_or_default();
                dir.join(&t).to_string_lossy().into_owned()
            };
        }
        p
    }

    /// 处理一条 svc 系统调用。返回值写 x0；exit 系设置 cpu.exit_code。
    /// CPU 访存故障 → SIGSEGV（有 handler 则投递，否则终止）
    pub fn on_cpu_fault(&mut self, cpu: &mut vela_cpu::Cpu, addr: u64) {
        if std::env::var("VELA_SYSTRACE").is_ok() {
            std::eprintln!("[sigsegv] pid={} addr={:#x} pc={:#x} insn={:#010x} sp={:#x} x0={:#x} x1={:#x} x2={:#x}", self.pid, addr, cpu.pc, u32::from_le_bytes(self.mem.read_bytes(cpu.pc,4).try_into().unwrap_or([0;4])), cpu.sp, cpu.x[0], cpu.x[1], cpu.x[2]);
        }
        let h = self.sigactions[11];
        if h != 0 {
            let r = self.restorers[11];
            self.deliver_signal(cpu, 11, h, r, cpu.pc);
        } else {
            if std::env::var("VELA_REGDUMP").is_ok() {
                for i in 0..31 { std::eprintln!("REG x{}={:#x}", i, cpu.x[i]); }
                std::eprintln!("REG sp={:#x} pc={:#x} fault={:#x}", cpu.sp, cpu.pc, addr);
                // dump x23 附近的 link_map 字段（904/816 等）
                for off in [0usize, 8, 16, 24, 32, 40, 48, 752, 760, 816, 824, 832, 840, 848, 856, 864, 872, 880, 888, 896, 904, 912] {
                    let b = self.mem.read_bytes(cpu.x[23] + off as u64, 8);
                    std::eprintln!("LM x23+{} = {:#x}", off, u64::from_le_bytes(b.try_into().unwrap_or([0;8])));
                }
                // 遍历 link_map 链（l_addr+8=l_name, +24=l_next）
                let mut cur = cpu.x[23];
                for _ in 0..8 {
                    if cur == 0 { break; }
                    let h = self.mem.read_bytes(cur, 40);
                    let la = u64::from_le_bytes(h[0..8].try_into().unwrap());
                    let np = u64::from_le_bytes(h[8..16].try_into().unwrap());
                    let next = u64::from_le_bytes(h[24..32].try_into().unwrap());
                    let name = if np != 0 {
                        let ns = self.mem.read_bytes(np, 96);
                        let s: String = ns.iter().take_while(|&&c| c != 0).map(|&c| c as char).collect();
                        s
                    } else { String::new() };
                    std::eprintln!("WALK map={:#x} l_addr={:#x} name={:?} next={:#x}", cur, la, name, next);
                    cur = next;
                }
            }
            if let Ok(spec) = std::env::var("VELA_DUMP") {
                // VELA_DUMP=addr:len
                let mut it = spec.split(':');
                let a = u64::from_str_radix(it.next().unwrap().trim_start_matches("0x"), 16).unwrap_or(0);
                let n = it.next().and_then(|v| usize::from_str_radix(v, 10).ok()).unwrap_or(256);
                let d = self.mem.read_bytes(a, n);
                for i in (0..n).step_by(16) {
                    std::eprint!("{:08x}:", a + i as u64);
                    for j in 0..16 { std::eprint!(" {:02x}", d[i + j]); }
                    std::eprintln!();
                }
            }
            cpu.exit_code = Some(139); // 无处理器：默认终止
            self.dead = true;
            if self.pid != 1 {
                let mut s2 = self.shared.lock().unwrap();
                s2.exits.insert(self.pid, 139);
            }
        }
    }

    /// 虚拟 /proc：把当前进程/系统快照写到 rootfs/proc（宿主真实目录），open/getdents 照常读
    fn refresh_proc(&self) {
        let pd = self.root.join("proc");
        let _ = std::fs::create_dir_all(&pd);
        // 全局文件
        for (name, src) in [("uptime", "/proc/uptime"), ("loadavg", "/proc/loadavg"), ("meminfo", "/proc/meminfo"), ("net/dev", "/proc/net/dev"), ("net/route", "/proc/net/route"), ("net/arp", "/proc/net/arp")] {
            let dst = pd.join(name);
            if let Some(par) = dst.parent() { let _ = std::fs::create_dir_all(par); }
            if dst.exists() { continue; } // 全局只生成一次（uptime 略旧无妨）
            if let Ok(c) = std::fs::read_to_string(src) { let _ = std::fs::write(&dst, c); }
        }
        let _ = std::fs::write(pd.join("cpuinfo"), "processor\t: 0\nBogoMIPS\t: 100.00\nFeatures\t: fp asimd\nCPU implementer\t: 0x41\nCPU architecture\t: 8\n\n");
        let _ = std::fs::write(pd.join("version"), "Linux version 6.1.0-vela (aarch64) #1 SMP\n");
        let _ = std::fs::write(pd.join("stat"), "cpu  100 0 50 9000 0 0 0 0 0 0\ncpu0 100 0 50 9000 0 0 0 0 0 0\nintr 0\nctxt 0\nbtime 1735000000\nprocesses 10\nprocs_running 1\nprocs_blocked 0\n");
        // 进程快照
        let mut pids: Vec<u64> = Vec::new();
        if let Ok(s2) = self.shared.lock() {
            for &pp in s2.ppid.keys() { pids.push(pp); }
        }
        if !pids.contains(&self.pid) { pids.push(self.pid); }
        for &pid in &pids {
            let pdir = pd.join(pid.to_string());
            let _ = std::fs::create_dir_all(&pdir);
            let ppid = if pid == self.pid { self.ppid_get() } else { if let Ok(s2) = self.shared.lock() { s2.ppid.get(&pid).copied().unwrap_or(0) } else { 0 } };
            let comm = if pid == self.pid { "bash" } else { "child" };
            let _ = std::fs::write(pdir.join("comm"), format!("{}\n", comm));
            let _ = std::fs::write(pdir.join("cmdline"), format!("{}\0", comm));
            let _ = std::fs::write(pdir.join("status"), format!("Name:\t{}\nState:\tS (sleeping)\nPid:\t{}\nPPid:\t{}\nUid:\t0\t0\t0\t0\nGid:\t0\t0\t0\t0\nThreads:\t1\n", comm, pid, ppid));
            let _ = std::fs::write(pdir.join("stat"), format!("{} ({}) S {} {} 0 0 0 0 0 0 0 0 0 0 0 0 0 0 1 0 0 {} 1048576 128 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0\n", pid, comm, ppid, ppid, pid));
        }
        // self → 本进程
        let selfl = pd.join("self");
        let _ = std::fs::remove_file(&selfl);
        let _ = std::os::unix::fs::symlink(self.pid.to_string(), &selfl);
    }

    fn ppid_get(&self) -> u64 {
        if let Ok(s2) = self.shared.lock() { s2.ppid.get(&self.pid).copied().unwrap_or(0) } else { 0 }
    }

    pub fn syscall(&mut self, cpu: &mut vela_cpu::Cpu) -> i64 {
        // 投递别的进程发来的信号（kill/SIGCHLD）：每次 syscall 边界轮询。
        // rt_sigreturn 期间不投：嵌套帧会覆盖待恢复的 ucontext。
        loop {
            if cpu.x[8] == SYS_RT_SIGRETURN as u64 { break; }
            let sig = {
                let mut s = self.shared.lock().unwrap();
                let q = s.sigq.entry(self.pid).or_default();
                if q.is_empty() { break; }
                q.remove(0)
            };
            let h = self.sigactions[sig];
            if h != 0 {
                self.deliver_signal(cpu, sig, h, self.restorers[sig], cpu.pc);
                // 本次 syscall 被信号中断：不执行，handler 返回后从 svc+4 继续；
                // 一次边界只投一个（嵌套帧会被 sigreturn 顶掉）
                return 0;
            } else if sig != SIGCHLD {
                // 默认动作：终止（128+sig）
                cpu.exit_code = Some(128 + sig as i64);
                return 0;
            }
            // SIGCHLD 无 handler = 忽略
        }
        let num = cpu.x[8];
        // fd 参数翻译：guest fd -> 宿主 fd（fdmap 存在时生效）
        {
            let fd_in_a0 = matches!(num, 63|64|57|62|80|61|25|29|71|67|66|78|73|216|59|48); // 23/24 dup 除外：分支内自行查 fdmap，双重翻译会把 old 破坏
            let fd_in_a1 = matches!(num, 56|48); // openat/faccessat dirfd
            if fd_in_a0 {
                if num == 57 { self.last_gfd = Some(cpu.x[0] as i32); }
                if let Some(h) = self.fdmap.get(&(cpu.x[0] as i32)) { cpu.x[0] = *h as u64; }
            }
            if fd_in_a1 {
                if let Some(h) = self.fdmap.get(&(cpu.x[0] as i32)) { cpu.x[0] = *h as u64; }
            }
        }
        let a = |i: usize| cpu.x[i];
        {
            if std::env::var("VELA_SYSTRACE").is_ok() {
                std::eprintln!("SYS {} a0={:#x} a1={:#x} a2={:#x} pc={:#x} lr={:#x}", num, a(0), a(1), a(2), cpu.pc, cpu.x[30]);
            }
            match num {
            SYS_EXIT_GROUP => {
                if std::env::var("VELA_EXITDUMP").is_ok() {
                    for pa in [0x7eff5bbb8u64, 0x7eff5bbc0, 0x7eff5bbbb, 0x7efe4efe5] {
                        let b = self.mem.read_bytes(pa, 24);
                        std::eprintln!("[XD] {:#x} = {:02x?}", pa, b);
                    }
                }
                let c0 = a(0) as i64;
                cpu.exit_code = Some(c0);
                self.dead = true;
                // 释放本进程持有的宿主 fd 引用（全局计数归零关闭 → 管道另一端见 EOF）
                {
                    let mut s = self.shared.lock().unwrap();
                    let mut hset = std::collections::HashSet::new();
                    let hosts: Vec<i32> = self.fdmap.values().filter(|h| hset.insert(**h)).copied().collect();
                    for fd in self.fds.keys().copied().collect::<Vec<i32>>() {
                        let e = s.host_refs.entry(fd).and_modify(|c| { *c = c.saturating_sub(1); }).or_insert(1);
                        if *e == 0 {
                            s.host_refs.remove(&fd);
                            let _ = self.pipes.remove(&fd);
                            unsafe { close(fd); }
                        }
                    }
                    for fd in hosts {
                        if fd <= 2 && self.fdmap.get(&fd) == Some(&fd) { continue; } // std fd：宿主 std 不由 guest 关
                        let e = s.host_refs.entry(fd).and_modify(|c| { *c = c.saturating_sub(1); }).or_insert(1);
                        if *e == 0 {
                            s.host_refs.remove(&fd);
                            let _ = self.pipes.remove(&fd);
                            unsafe { close(fd); }
                        }
                    }
                }
                self.fds.clear();
                self.fdmap.clear();
                if let Some(sv) = self.child_saved_fds {
                    // 子进程退出：把宿主 fd0/1/2 恢复为 fork 时的快照（撤销 dup2 重定向的泄漏）
                    for (fd, snapfd) in sv.iter().enumerate() {
                        if *snapfd >= 0 { unsafe { close(fd as i32); dup2(*snapfd, fd as i32); close(*snapfd); } }
                    }
                    if std::env::var("VELA_SYSTRACE").is_ok() {
                        std::eprintln!("[exit] pid={} restored fds {:?}", self.pid, sv);
                    }
                }
                if std::env::var("VELA_SYSTRACE").is_ok() {
                    let s = self.shared.lock().unwrap();
                    std::eprintln!("[exit] pid={} code={} host_refs={:?}", self.pid, c0, s.host_refs);
                }
                if self.pid != 1 {
                    let mut s = self.shared.lock().unwrap();
                    s.exits.insert(self.pid, c0);
                    if let Some(pp) = s.ppid.get(&self.pid).copied() {
                        s.sigq.entry(pp).or_default().push(SIGCHLD);
                    }
                }
                0
            }
            SYS_EXIT => {
                // 线程退出：非最后一个线程只结束本 Cpu（-3 哨兵）；最后一个 = 进程退出
                let c0 = a(0) as i64;
                let tid = if cpu.tid != 0 { cpu.tid } else { self.pid };
                self.live_threads.retain(|t| *t != tid);
                if self.live_threads.is_empty() {
                    cpu.exit_code = Some(c0);
                    if self.pid != 1 {
                        let mut s = self.shared.lock().unwrap();
                        s.exits.insert(self.pid, c0);
                        if let Some(pp) = s.ppid.get(&self.pid).copied() {
                            s.sigq.entry(pp).or_default().push(SIGCHLD);
                        }
                    }
                } else {
                    // CHILD_CLEARTID：写 0 并 futex 唤醒 join 者
                    if let Some(addr) = self.cleartid.remove(&tid) {
                        if std::env::var("VELA_SYSTRACE").is_ok() { std::eprintln!("[thread-exit] tid={} cleartid={:#x}", tid, addr); }
                        self.mem.write_bytes(addr, &0u64.to_le_bytes());
                        if let Some(q) = self.futexes.get_mut(&addr) {
                            self.futex_woken.extend(q.drain(..));
                        }
                    }
                    cpu.exit_code = Some(-3);
                }
                0
            }
            SYS_CLONE => {
                let flags = a(0);
                if flags & 0x100 != 0 {
                    // CLONE_VM：同进程新线程（绿线程，共享内存）
                    let tid = self.next_tid;
                    self.next_tid += 1;
                    let mut snap = ForkSnap {
                        x: cpu.x, sp: if a(1) != 0 { a(1) } else { cpu.sp }, pc: cpu.pc + 4,
                        n: cpu.n, z: cpu.z, c: cpu.c, v: cpu.v,
                        q: cpu.q, tpidr: cpu.tpidr,
                    };
                    snap.x[0] = 0;
                    if flags & 0x0008_0000 != 0 { snap.tpidr = a(3); } // CLONE_SET_TLS
                    if flags & 0x0010_0000 != 0 { self.mem.write_bytes(a(2), &tid.to_le_bytes()); } // PARENT_SETTID
                    if std::env::var("VELA_SYSTRACE").is_ok() {
                        let mut buf = [0u8; 8];
                        self.mem.read(a(2), &mut buf);
                        std::eprintln!("[clone] tid={} tls={:#x} a2={:#x} a3={:#x} a4={:#x} readback={:?}", tid, snap.tpidr, a(2), a(3), a(4), &buf);
                    }
                    if flags & 0x0100_0000 != 0 { self.mem.write_bytes(a(4), &tid.to_le_bytes()); } // CHILD_SETTID：glibc pd->tid 靠它（join 读这个字段）
                    if flags & 0x0020_0000 != 0 { self.cleartid.insert(tid, a(4)); } // CHILD_CLEARTID
                    self.live_threads.push(tid);
                    self.thread_pending.push(ThreadSpawn { tid, snap });
                    tid as i64
                } else {
                    let child_pid = {
                        let mut s = self.shared.lock().unwrap();
                        let p = s.next_pid;
                        s.next_pid += 1;
                        p
                    };
                    self.shared.lock().unwrap().ppid.insert(child_pid, self.pid);
                    // 宿主 fd 引用是全局的：fork 让父+子各持一份
                    for v in self.fds.values_mut() { *v += 1; }
                    {
                        let mut s = self.shared.lock().unwrap();
                        for h in self.fdmap.values() { *s.host_refs.entry(*h).or_insert(1) += 1; }
                    }
                    let mut snap = ForkSnap {
                        x: cpu.x, sp: cpu.sp, pc: cpu.pc + 4,
                        n: cpu.n, z: cpu.z, c: cpu.c, v: cpu.v,
                        q: cpu.q, tpidr: cpu.tpidr,
                    };
                    snap.x[0] = 0; // 子进程返回 0
                    let saved = [-1i32, -1, -1]; // fdmap 模式：std 重定向只发生在 fdmap 层，宿主 std fd 不动
                    let child = Process {
                        mem: self.mem.clone(),
                        entry: 0, stack_top: 0,
                        cwd: self.cwd.clone(),
                        nb_fds: self.nb_fds.clone(),
                        child_saved_fds: Some(saved),
                        dead: false,
                        brk: self.brk, mmap_top: self.mmap_top,
                        vmas: self.vmas.clone(),
                        fds: self.fds.clone(),
                        fdmap: self.fdmap.clone(),
                        last_gfd: None,
                        force_eof: false,
                        pipes: self.pipes.clone(),
                        sigactions: self.sigactions,
                        restorers: self.restorers,
                        root: self.root.clone(),
                        exe_host_path: self.exe_host_path.clone(),
                        pid: child_pid,
                        children: Vec::new(),
                        thread_pending: Vec::new(),
                        live_threads: vec![child_pid],
                        next_tid: 2,
                        futexes: HashMap::new(),
                        futex_woken: Vec::new(),
                        cleartid: HashMap::new(),
                        shared: self.shared.clone(),
                        fork_pending: Vec::new(),
                    };
                    if std::env::var("VELA_SYSTRACE").is_ok() {
                        std::eprintln!("[fork] parent pid={} -> child pid={} snap_pc={:#x} snap_x0={:#x}", self.pid, child_pid, snap.pc, snap.x[0]);
                    }
                    self.children.push(child_pid);
                    self.fork_pending.push((child, snap));
                    child_pid as i64
                }
            }
            SYS_WAIT4 => {
                let want = a(0) as i64;
                let s = self.shared.lock().unwrap();
                let done: Option<u64> = if want == -1 {
                    self.children.iter().find(|c| s.exits.contains_key(c)).copied()
                } else if want > 0 && s.exits.contains_key(&(want as u64)) {
                    Some(want as u64)
                } else { None };
                if std::env::var("VELA_SYSTRACE").is_ok() {
                    std::eprintln!("[wait4] pid={} want={} children={:?} exits={:?}", self.pid, want, self.children, s.exits);
                }
                if let Some(t) = done {
                    let code = s.exits[&t];
                    drop(s);
                    self.children.retain(|c| *c != t);
                    // 状态：低 8 位 = 退出码 << 8
                    let st = (code as u32 & 0xff) << 8; let st = st.to_le_bytes();
                    self.mem.write_bytes(a(1), &st);
                    t as i64
                } else if self.children.iter().any(|c| !s.exits.contains_key(c)) {
                    cpu.blocked = true;
                    0
                } else {
                    -10 // ECHILD
                }
            }
            SYS_PIPE2 => {
                let mut f: [i32; 2] = [0; 2];
                let r = unsafe { pipe(f.as_mut_ptr()) };
                if r == 0 {
                    self.fds.insert(f[0], 1);
                    self.fds.insert(f[1], 1);
                    self.pipes.insert(f[0]);
                    self.pipes.insert(f[1]);
                    // 注册到 fdmap：guest fd = 最小空位
                    {
                        let mut m: [i32; 2] = [0, 0];
                        for i in 0..2 {
                            let mut g = 3i32;
                            while self.fdmap.contains_key(&g) { g += 1; }
                            self.fdmap.insert(g, f[i]);
                            { let mut s2 = self.shared.lock().unwrap(); *s2.host_refs.entry(f[i]).or_insert(0) += 1; }
                            m[i] = g;
                        }
                        f = m;
                    }
                    // 非阻塞：read/write 得 EAGAIN 时让出调度，恢复后重试
                    unsafe { fcntl(f[0], 4 /*F_SETFL*/, 0x800 /*O_NONBLOCK*/) };
                    unsafe { fcntl(f[1], 4, 0x800) };
                    self.nb_fds.insert(f[0]);
                    self.nb_fds.insert(f[1]);
                    if std::env::var("VELA_SYSTRACE").is_ok() { std::eprintln!("[pipe] host_fds={:?} guest_fds={:?} fdmap={:?}", self.fds.keys().collect::<Vec<_>>(), f, self.fdmap); }
                    self.mem.write_bytes(a(0), &f[0].to_le_bytes());
                    self.mem.write_bytes(a(0) + 4, &f[1].to_le_bytes());
                }
                r as i64
            }
            SYS_GETPPID => if self.pid == 1 { 0 } else { 1 },
            SYS_CLONE3 => -38,
            SYS_WRITE => {
                if std::env::var("VELA_SYSTRACE").is_ok() { std::eprintln!("[write] fd={} len={}", a(0) as i32, a(2)); }
                let fd = a(0) as i32;
                let hfd = if fd > 2 { self.fdmap.get(&fd).copied().unwrap_or(fd) } else { fd };
                let buf = self.mem.read_bytes(a(1), a(2) as usize);
                let r = (unsafe { write(hfd, buf.as_ptr(), buf.len()) }) as i64;
                let werr = std::io::Error::last_os_error().raw_os_error().unwrap_or(0);
                if r == -1 && werr == 11 && self.pipes.contains(&fd) {
                    cpu.blocked = true;
                    return 0;
                }
                if r == -1 && werr != 0 {
                    // 错误返回负 errno（裸 -1 会被解释成 EPERM）
                    return -(werr as i64);
                }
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
                // guest fd → 宿主 fd（fdmap 缺失时保持原值，兼容历史直通行为）
                let hfd = if fd > 2 { self.fdmap.get(&fd).copied().unwrap_or(fd) } else { fd };
                let len = a(2) as usize;
                let mut buf = vec![0u8; len];
                let r = unsafe { read(hfd, buf.as_mut_ptr(), len) };
                if r > 0 {
                    self.mem.write_bytes(a(1), &buf[..r as usize]);
                }
                let err = std::io::Error::last_os_error().raw_os_error().unwrap_or(0);
                if r == -1 && err != 0 && !(err == 11 && self.pipes.contains(&fd)) {
                    // Linux 语义：错误必须返回负 errno（裸 -1 会被 musl/glibc 解释成 EPERM）
                    return -(err as i64);
                }
                if std::env::var("VELA_SYSTRACE").is_ok() {
                    std::eprintln!("[read] fd={} len={} r={} ispipe={} errno={}", fd, len, r, self.pipes.contains(&fd), err);
                }
                if r == -1 && err == 9 {
                    let lst = std::fs::read_dir("/proc/self/fd").map(|d| d.filter_map(|e| e.ok().map(|e| e.file_name().to_string_lossy().to_string())).collect::<Vec<_>>()).unwrap_or_default();
                    let tgt = std::fs::read_link(format!("/proc/self/fd/{}", fd)).map(|p| p.to_string_lossy().to_string()).unwrap_or_default();
                    let t4 = std::fs::read_link("/proc/self/fd/4").map(|p| p.to_string_lossy().to_string()).unwrap_or_default();
                    std::eprintln!("[read] EBADF hostfd={} target={:?} fd4={:?} /proc/fd={:?} fdmap={:?}", fd, tgt, t4, lst, self.fdmap);
                }
                if r == -1 && err == 11 {
                    if self.force_eof {
                        // 调度层判定写端已全部退出：EOF
                        self.force_eof = false;
                        return 0;
                    }
                    if self.pipes.contains(&fd) {
                        // EAGAIN：让出，恢复后从 svc 重试
                        cpu.blocked = true;
                        return 0;
                    }
                }
                r as i64
            }
            SYS_OPENAT => {
                let path = self.mem.read_cstr(a(1));
                if path.starts_with("/proc") { self.refresh_proc(); }

                // 宿主的 x86 ld.so.cache 会污染 guest loader：强制不可见
                if path.ends_with("ld.so.cache") { return ENOENT; }
                // /dev/null 等设备节点：rootfs 里没有设备文件，映射到宿主
                if path == "/dev/null" {
                    let r = unsafe { open(b"/dev/null\0".as_ptr().cast(), 2 /* O_RDWR */, 0) };
                    if r >= 0 {
                        self.fds.insert(r, 1);
                        let mut g = 3i32;
                        while self.fdmap.contains_key(&g) { g += 1; }
                        self.fdmap.insert(g, r);
                        return g as i64;
                    }
                }
                let hpath = self.host_path(&path);
                let mut cpath = hpath.into_bytes();
                cpath.push(0);
                let r = unsafe { open(cpath.as_ptr().cast(), Self::host_flags(a(2)) as i32, a(3) as u32) };
                let mut gret: i64 = r as i64;
                if r >= 0 {
                    self.fds.insert(r, 1);
                    // 分配 guest fd（>=3 最小空位）
                    let mut g = 3i32;
                    while self.fdmap.contains_key(&g) { g += 1; }
                    self.fdmap.insert(g, r);
                    { let mut s = self.shared.lock().unwrap(); *s.host_refs.entry(r).or_insert(0) += 1; }
                    gret = g as i64;
                }
                let _ = gret;
                // 失败必须返回 -errno（guest 侧 musl 依赖返回值取 errno；透传 -1 会被当成 EPERM）
                let ret_open = if r >= 0 { gret } else {
                    -(std::io::Error::last_os_error().raw_os_error().unwrap_or(2) as i64)
                };
                // SYSTRACE 段不改动语义
                let syson = std::env::var("VELA_SYSTRACE").is_ok();
                if !syson {
                    return ret_open;
                }
                if syson {
                    let e = std::io::Error::last_os_error().raw_os_error().unwrap_or(0);
                    let host_view = if a(1) > 0x4000_0000_0000 { unsafe { std::slice::from_raw_parts(a(1) as *const u8, 24) } } else { &[] };
                    if a(1) > 0x4000_0000_0000 {
                        let maps = std::fs::read_to_string("/proc/self/maps").unwrap_or_default();
                        let p = a(1);
                        for line in maps.lines() {
                            let mut it = line.split_whitespace();
                            if let Some(rge) = it.next() {
                                let mut ab = rge.split('-');
                                if let (Some(lo), Some(hi)) = (ab.next(), ab.next()) {
                                    let (lo, hi) = (u64::from_str_radix(lo,16).unwrap_or(0), u64::from_str_radix(hi,16).unwrap_or(0));
                                    if p >= lo && p < hi { std::eprintln!("[FOUND] ptr={:#x} in {}", p, line); }
                                }
                            }
                        }
                    }
                    if a(1) > 0x4000_0000_0000 {
                        for &(b,h,l) in &self.mem.native { std::eprintln!("[NTBL] b={:#x} h={:#x} l={:#x}", b, h, l); }
                        let arena = self.mem.read_bytes(0x7efdff000, 128);
                        std::eprintln!("[ARENA] {:02x?}", arena);
                        let brkbuf = self.mem.read_bytes(0x40042000, 64);
                        std::eprintln!("[BRKBUF] {:02x?}", brkbuf);
                    }
                    std::eprintln!("[ret] openat ptr={:#x} raw={:02x?} flags={:#x}={} errno={} hpath={}", a(1), &self.mem.read_bytes(a(1), 160), a(2), r, e, String::from_utf8_lossy(&cpath[..cpath.len().saturating_sub(1)]));
                                    }
                ret_open
            }
            SYS_CLOSE => {
                // close(gfd)：删该 guest 映射；宿主 fd 仅当无其它 guest 引用才走引用计数/真关
                let gfd = self.last_gfd.take().unwrap_or(a(0) as i32);
                let fd = a(0) as i32;
                let had_map = gfd > 2 && self.fdmap.contains_key(&gfd);
                self.fdmap.remove(&gfd);
                if !had_map {
                    // guest 层已无此 fd（重复 close）：假成功，不再触碰全局计数
                    if std::env::var("VELA_SYSTRACE").is_ok() { std::eprintln!("[close] gfd={} EBADF (fake ok)", gfd); }
                    0
                } else {
                let fd = a(0) as i32;
                let local_mapped = self.fdmap.values().any(|h| *h == fd);
                let real_close = if local_mapped || fd <= 2 {
                    // 宿主 std fd（0/1/2）永不真关——bash 重定向恢复会 close 其别名，关掉即失终端
                    false
                } else {
                    // 全局引用计数（跨进程）：归零才真关
                    let mut s = self.shared.lock().unwrap();
                    let zero = match s.host_refs.get_mut(&fd) {
                        Some(c) => { *c = c.saturating_sub(1); *c == 0 }
                        None => {
                            // 未注册（老路径）：局部计数兜底
                            match self.fds.get_mut(&fd) {
                                Some(cnt) => { *cnt -= 1; *cnt == 0 }
                                None => true,
                            }
                        }
                    };
                    if zero { s.host_refs.remove(&fd); }
                    let _ = self.fds.remove(&fd);
                    zero
                };
                if std::env::var("VELA_SYSTRACE").is_ok() {
                    std::eprintln!("[close] gfd={} host={} refs={:?} real_close={} fdmap={:?}", gfd, fd, self.fds.get(&fd), real_close, self.fdmap);
                }
                if real_close {
                    self.fds.remove(&fd);
                    (unsafe { 
                let _ = self.pipes.remove(&(a(0) as i32));close(fd) }) as i64
                } else {
                    // 还有多份引用：假成功
                    0
                }
                }
            }
            SYS_LSEEK => unsafe { lseek(a(0) as i32, a(1) as i64, a(2) as i32) },
            SYS_PREAD64 => {
                let len = a(2) as usize;
                let mut buf = vec![0u8; len];
                let n = unsafe { pread(a(0) as i32, buf.as_mut_ptr(), len, a(3) as i64) };
                if n > 0 {
                    self.mem.write_bytes(a(1), &buf[..n as usize]);
                }
                n as i64
            }
            SYS_BRK => {
                let req = a(0);
                if req != 0 {
                    // 上限：brk 区最多 256MiB（超过报失败返回当前断点，glibc/malloc 会转 mmap）
                    if req > self.brk && req > (self.brk & !0xFFFF) + (256 << 20) {
                        if std::env::var("VELA_SYSTRACE").is_ok() { std::eprintln!("[ret] brk req={:#x} 超限拒绝", req); }
                        return self.brk as i64;
                    }
                    let old = self.brk & !(PAGE - 1);
                    if req > self.brk {
                        self.mem.map(old, (req & !(PAGE - 1)) - old + PAGE, 3);
                    }
                    if std::env::var("VELA_SYSTRACE").is_ok() { std::eprintln!("[ret] brk req={:#x} old={:#x}", req, self.brk); }
                    // Linux 语义：成功返回新断点（可小于当前，即收缩）
                    self.brk = req;
                }
                if std::env::var("VELA_SYSTRACE").is_ok() { std::eprintln!("[ret] brk req={:#x} -> {:#x}", req, self.brk); }
                self.brk as i64
            }
            SYS_MMAP => {
                // aarch64: (addr, len, prot, prot, flags, fd, off) → flags=a(3)
                let flags = a(3);
                let len = (a(1) + PAGE - 1) & !(PAGE - 1);
                let gprot = ((a(2) & 4 != 0) as u8) << 2 | ((a(2) & 2 != 0) as u8) << 1 | ((a(2) & 1 != 0) as u8);
                // 与既有 VMA 是否重叠
                let overlaps = |vmas: &[(u64, u64)], s: u64, e: u64| -> bool {
                    vmas.iter().any(|(vs, ve)| s < *ve && *vs < e)
                };
                let ret = if flags & 0x10 != 0 && a(0) != 0 {
                    let fixed = a(0) & !(PAGE - 1);
                    // MAP_FIXED_NOREPLACE(0x100000)：重叠必须报 EEXIST
                    if flags & 0x100000 != 0 && overlaps(&self.vmas, fixed, fixed + len) {
                        return -17; // EEXIST
                    }
                    self.mem.unmap(fixed, len); // MAP_FIXED 先拆旧映射（新映射内容 = 文件数据/零）
                    // MAP_FIXED 覆盖中间时必须拆分 VMA（整段丢弃会让上层的洞"消失"，
                    // 之后 mmap(NULL) 会把新对象叠到仍然有效的映射上 —— libc 覆盖 libm 的根因）
                    {
                        let mut split: Vec<(u64, u64)> = Vec::new();
                        self.vmas.retain(|(vs, ve)| {
                            let (vs, ve) = (*vs, *ve);
                            if fixed < ve && vs < fixed + len {
                                if vs < fixed { split.push((vs, fixed)); }
                                if ve > fixed + len { split.push((fixed + len, ve)); }
                                false
                            } else { true }
                        });
                        self.vmas.extend(split);
                    }
                    fixed
                } else {
                    // 无提示：自顶向下找第一个无重叠的空洞（2MiB 大分配做对齐，
                    // 模拟 glibc/内核的 canonical 布局，避免 pymalloc arena 撞已映射区）
                    let align: u64 = if len >= (2 << 20) { (2 << 20) - 1 } else { PAGE - 1 };
                    let mut cand = self.mmap_top.saturating_sub(len) & !align;
                    if std::env::var("VELA_SYSTRACE").is_ok() {
                        std::eprintln!("[mmap-alloc] top={:#x} len={:#x} cand0={:#x} vmas={:?}", self.mmap_top, len, cand, self.vmas);
                    }
                    let mut guard = 0u32;
                    loop {
                        // 找与 [cand, cand+len) 相交的所有 VMA，取其中【最低】的起点
                        // 作为新上界（自顶向下：整段必须落在所有障碍之下）
                        let mut floor: Option<u64> = None;
                        for (vs, ve) in &self.vmas {
                            if cand < *ve && *vs < cand + len {
                                floor = Some(floor.map_or(*vs, |f: u64| f.min(*vs)));
                            }
                        }
                        if cand < self.brk + (256 << 20) && cand + len > self.brk {
                            let b = self.brk + (256 << 20);
                            floor = Some(floor.map_or(b, |f: u64| f.min(b)));
                        }
                        match floor {
                            None => break,
                            Some(f) => {
                                if f <= align { return -12; } // ENOMEM
                                let nc = (f & !align).saturating_sub(len) & !align;
                                if nc >= cand { return -12; } // 无法继续下移，防死循环
                                cand = nc;
                                guard += 1;
                                if guard > 10000 { return -12; } // ENOMEM
                            }
                        }
                    }
                    self.mmap_top = cand + len;
                    cand
                };
                self.mem.map(ret, len, gprot);
                // 登记非重叠 VMA（MAP_FIXED 覆盖段已在上面清掉）
                self.vmas.push((ret, ret + len));
                self.vmas.sort();
                if std::env::var("VELA_SYSTRACE").is_ok() {
                    std::eprintln!("[mmap] ret={:#x} len={:#x} prot={:#x} flags={:#x} fd={} off={:#x}", ret, len, gprot, flags, a(4), a(5));
                }
                if flags & 0x20 == 0 && a(4) != 0 && a(4) != 0xffffffffffffffff {
                    // fd-backed：pread 进映射（缺页尾自动保持零）
                    let mut buf = vec![0u8; a(1) as usize];
                    let n = unsafe { pread(a(4) as i32, buf.as_mut_ptr(), buf.len(), a(5) as i64) };
                    if n > 0 {
                        self.mem.write_raw(ret, &buf[..n as usize]);
                    }
                }
                if std::env::var("VELA_SYSTRACE").is_ok() {
                    std::eprintln!("[ret] mmap addr={:#x} len={:#x} fixed={} -> {:#x} fd={}", a(0), a(1), flags & 0x10 != 0, ret, a(4) as u32);
                }
                ret as i64
            }
            SYS_MUNMAP => {
                let start = a(0) & !(PAGE - 1);
                let len = (a(1) + PAGE - 1) & !(PAGE - 1);
                self.mem.unmap(start, len);
                // munmap 覆盖中间时同样要拆分，而不是整段丢弃
                {
                    let end = start + len;
                    let mut split: Vec<(u64, u64)> = Vec::new();
                    self.vmas.retain(|(vs, ve)| {
                        let (vs, ve) = (*vs, *ve);
                        if start < ve && vs < end {
                            if vs < start { split.push((vs, start)); }
                            if ve > end { split.push((end, ve)); }
                            false
                        } else { true }
                    });
                    self.vmas.extend(split);
                }
                0
            }
            SYS_MPROTECT => {
                let np = ((a(2) & 4 != 0) as u8) << 2 | ((a(2) & 2 != 0) as u8) << 1 | ((a(2) & 1 != 0) as u8);
                if std::env::var("VELA_SYSTRACE").is_ok() {
                    std::eprintln!("[mprotect] {:#x} len={:#x} prot={:#x}", a(0), a(1), np);
                }
                self.mem.mprotect(a(0) & !(PAGE - 1), (a(1) + PAGE - 1) & !(PAGE - 1), np);
                0
            }
            SYS_MADVISE => 0,
            SYS_MKDIR => {
                // aarch64 generic ABI：34 = mkdirat(dirfd, path, mode)
                let dfd = a(0) as i32;
                if dfd == -100 /* AT_FDCWD */ {
                    let p = self.host_path(&self.mem.read_cstr(a(1)));
                    let mut c = p.into_bytes(); c.push(0);
                    ns_ret(unsafe { mkdir(c.as_ptr().cast(), a(2) as u32) } as isize)
                } else {
                    // 相对 dirfd：临时换目录处理（VFS 简化）
                    let path = self.mem.read_cstr(a(1));
                    let full = self.host_path(&path);
                    let mut c = full.into_bytes(); c.push(0);
                    ns_ret(unsafe { mkdir(c.as_ptr().cast(), a(2) as u32) } as isize)
                }
            }
            SYS_MKDIRAT => {
                let p = self.host_path(&self.mem.read_cstr(a(1)));
                let mut c = p.into_bytes(); c.push(0);
                ns_ret(unsafe { mkdir(c.as_ptr().cast(), a(2) as u32) } as isize)
            }
            SYS_CHMOD => {
                let p = self.host_path(&self.mem.read_cstr(a(0)));
                let mut c = p.into_bytes(); c.push(0);
                ns_ret(unsafe { chmod(c.as_ptr().cast(), a(1) as u32) } as isize)
            }
            SYS_FCHMOD => ns_ret(unsafe { fchmod(a(0) as i32, a(1) as u32) } as isize),
            SYS_FCHMODAT => {
                // aarch64 generic 53 = fchmodat(dirfd, path, mode, flags)
                if a(1) == 0 { ns_ret(-2) }
                else {
                    let p = self.host_path(&self.mem.read_cstr(a(1)));
                    let mut c = p.into_bytes(); c.push(0);
                    let r = unsafe { chmod(c.as_ptr().cast(), a(2) as u32) };
                    let mut rr = r as isize;
                    if rr < 0 { rr = -(unsafe { *errno_ptr() } as isize); }
                    ns_ret(rr)
                }
            }
            SYS_UTIMENSAT => {
                // aarch64 generic：88 = utimensat(dirfd, path, timespec[2], flags)
                // futimens(fd, ts) 也走这里：path=NULL，此时按 dirfd 直调
                let dfd = a(0) as i32;
                if a(1) == 0 {
                    let ts = a(2);
                    let read_ts = |i: u64| -> (i64, i64) {
                        let b = self.mem.read_bytes(ts + i * 16, 16);
                        (i64::from_le_bytes(b[0..8].try_into().unwrap()), i64::from_le_bytes(b[8..16].try_into().unwrap()))
                    };
                    let (as_, an) = read_ts(0);
                    let (ms, mn) = read_ts(1);
                    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap();
                    let conv = |s: i64, n: i64, now: (u64, u32)| -> (i64, i64) {
                        if n == 0x3FFF_FFFF { (now.0 as i64, now.1 as i64) }
                        else if n == 0x3FFF_FFFE { (0, 0) }
                        else { (s, n) }
                    };
                    let (as2, an2) = conv(as_, an, (now.as_secs(), now.subsec_nanos()));
                    let (ms2, mn2) = conv(ms, mn, (now.as_secs(), now.subsec_nanos()));
                    let mut buf: [u8; 32] = [0; 32];
                    buf[0..8].copy_from_slice(&as2.to_le_bytes());
                    buf[8..16].copy_from_slice(&an2.to_le_bytes());
                    buf[16..24].copy_from_slice(&ms2.to_le_bytes());
                    buf[24..32].copy_from_slice(&mn2.to_le_bytes());
                    // guest 侧 futimens（dirfd+NULL path）：用 utimensat_at 包装（见下）
                    let unum: std::ffi::c_long = if cfg!(target_arch = "aarch64") { 88 } else { 280 };
                    let r = unsafe { syscall(unum, dfd as i64, 0i64, buf.as_ptr(), a(3) as i64) };
                    let r = if r == -38 { unsafe { utimensat_host(dfd, buf.as_ptr(), a(3) as u32) } } else { r as i32 };
                    ns_ret(r as isize)
                } else {
                let p = self.host_path(&self.mem.read_cstr(a(1)));
                let mut c = p.into_bytes(); c.push(0);
                let ts = a(2);
                let read_ts = |i: u64| -> (i64, i64) {
                    if ts == 0 { return (0, 0x3FFF_FFFF); } // times=NULL：atime/mtime 都设为现在
                    let b = self.mem.read_bytes(ts + i * 16, 16);
                    (i64::from_le_bytes(b[0..8].try_into().unwrap()), i64::from_le_bytes(b[8..16].try_into().unwrap()))
                };
                let (as_, an) = read_ts(0);
                let (ms, mn) = read_ts(1);
                let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap();
                let conv = |s: i64, n: i64, now: (u64, u32)| -> (i64, i64) {
                    if n == 0x3FFF_FFFF { (now.0 as i64, now.1 as i64) }      // UTIME_NOW
                    else if n == 0x3FFF_FFFE { (0, 0) }                        // UTIME_OMIT -> 用 0
                    else { (s, n) }
                };
                let (as2, an2) = conv(as_, an, (now.as_secs(), now.subsec_nanos()));
                let (ms2, mn2) = conv(ms, mn, (now.as_secs(), now.subsec_nanos()));
                // 宿主 utimensat 用 syscall 直调（libc utime 粒度不够）
                let mut buf: [u8; 32] = [0; 32];
                buf[0..8].copy_from_slice(&as2.to_le_bytes());
                buf[8..16].copy_from_slice(&an2.to_le_bytes());
                buf[16..24].copy_from_slice(&ms2.to_le_bytes());
                buf[24..32].copy_from_slice(&mn2.to_le_bytes());
                let unum: std::ffi::c_long = if cfg!(target_arch = "aarch64") { 88 } else { 280 };
                let mut r = unsafe { syscall(unum, -100i64 /* AT_FDCWD */, c.as_ptr(), buf.as_ptr(), a(3) as i64) };
                // qemu-aarch64 下 guest libc 的裸 syscall(280) 可能被 qemu 判为未知号 → ENOSYS；回退 libc 包装
                if r == -38 { r = unsafe { utimensat_host(-100, buf.as_ptr(), a(3) as u32) } as i64; }
                ns_ret(r as isize)
                }
            }
            SYS_NANOSLEEP => {
                let req = self.mem.read_bytes(a(0), 16);
                let mut rem = [0u8; 16];
                let r = unsafe { nanosleep(req.as_ptr(), rem.as_mut_ptr()) };
                if r < 0 { -(unsafe { *errno_ptr() } as i64) }
                else {
                    if a(1) != 0 { self.mem.write_bytes(a(1), &rem); }
                    0
                }
            }
            SYS_FSYNC => ns_ret(unsafe { fsync(a(0) as i32) } as isize),
            SYS_SENDFILE_A64 | SYS_SENDFILE => {
                // fd 均为 guest fd：映射到宿主；offset==NULL 语义 = 用并推进 in_fd 当前偏移
                let hfd_in = if a(1) > 2 { self.fdmap.get(&(a(1) as i32)).copied().unwrap_or(a(1) as i32) } else { a(1) as i32 };
                let hfd_out = if a(0) > 2 { self.fdmap.get(&(a(0) as i32)).copied().unwrap_or(a(0) as i32) } else { a(0) as i32 };
                let mut offv = if a(2) != 0 {
                    i64::from_le_bytes(self.mem.read_bytes(a(2), 8).try_into().unwrap())
                } else {
                    unsafe { lseek(hfd_in, 0, 1 /*SEEK_CUR*/) }
                };
                let r = unsafe { sendfile(hfd_out, hfd_in, &mut offv, a(3) as usize) };
                if r >= 0 {
                    if a(2) != 0 {
                        self.mem.write_bytes(a(2), &offv.to_le_bytes());
                    } else {
                        // 推进 in_fd 文件偏移（NULL offset 语义）
                        unsafe { lseek(hfd_in, offv, 0 /*SEEK_SET*/) };
                    }
                }
                ns_ret(r as isize)
            }
            SYS_TIMES => {
                // struct tms 4 * i64 clock ticks（100Hz）；简化为全 0 + 返回 uptime ticks
                let t = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs() * 100;
                let z = [0u8; 32];
                if a(0) != 0 { self.mem.write_bytes(a(0), &z); }
                t as i64
            }
            SYS_UMASK => ns_ret(unsafe { umask(a(0) as u32) } as isize),
            35 => { // unlinkat(dirfd, path, flags)
                let p = self.host_path(&self.mem.read_cstr(a(1)));
                let r = if a(2) & 0x200 != 0 { unsafe { rmdir(cstr_lit(&p)) } } else { unsafe { unlink(cstr_lit(&p)) } };
                ns_ret(r as isize)
            }
            36 => { // symlinkat(target, dirfd, linkpath)
                let t = self.mem.read_cstr(a(0));
                let p = self.host_path(&self.mem.read_cstr(a(2)));
                let mut c = p.into_bytes(); c.push(0);
                let mut ct = t.into_bytes(); ct.push(0);
                ns_ret(unsafe { symlink(ct.as_ptr().cast(), c.as_ptr().cast()) } as isize)
            }
            37 => { // linkat
                let p = self.host_path(&self.mem.read_cstr(a(1)));
                let q = self.host_path(&self.mem.read_cstr(a(3)));
                let mut c = p.into_bytes(); c.push(0);
                let mut d = q.into_bytes(); d.push(0);
                ns_ret(unsafe { link(c.as_ptr().cast(), d.as_ptr().cast()) } as isize)
            }
            38 => { // renameat
                let p = self.host_path(&self.mem.read_cstr(a(1)));
                let q = self.host_path(&self.mem.read_cstr(a(3)));
                let mut c = p.into_bytes(); c.push(0);
                let mut d = q.into_bytes(); d.push(0);
                ns_ret(unsafe { rename(c.as_ptr().cast(), d.as_ptr().cast()) } as isize)
            }
            54 => { // fchownat(dirfd, path, uid, gid)
                let p = self.host_path(&self.mem.read_cstr(a(1)));
                let mut c = p.into_bytes(); c.push(0);
                ns_ret(unsafe { chown(c.as_ptr().cast(), a(2) as u32, a(3) as u32) } as isize)
            }
            33 => { // mknodat
                let p = self.host_path(&self.mem.read_cstr(a(1)));
                let mut c = p.into_bytes(); c.push(0);
                ns_ret(unsafe { mknod(c.as_ptr().cast(), a(2) as u32, a(3) as u64) } as isize)
            }
            SYS_POLL_DUP => {
                // poll(fds, nfds, timeout)：非阻塞探测（沙箱 fd 都视作可读就绪/写就绪）
                let nfds = a(2) as usize;
                if nfds == 0 { return 0; }
                let base = a(1);
                let mut ready: i64 = 0;
                let want_in = 0x1u16; let want_out = 0x4u16;
                for i in 0..nfds {
                    let e = base + (i as u64) * 8;
                    let b = self.mem.read_bytes(e, 8);
                    let fd = i32::from_le_bytes(b[0..4].try_into().unwrap());
                    let events = u16::from_le_bytes(b[4..6].try_into().unwrap());
                    let mut revents: u16 = 0;
                    if fd >= 0 {
                        let h = self.fdmap.get(&fd).copied().unwrap_or(fd);
                        let is_tty = unsafe { isatty(h) } == 1;
                        // 沙箱限制：不真正 poll，TTY 输入有 pending 则可读，其它 fd 视为就绪
                        let mut has_input = false;
                        has_input = true; // 沙箱无异步输入队列：保守视为可读，避免 wget 卡死
                        if (events & want_in) != 0 && (is_tty && has_input || !is_tty) { revents |= want_in; }
                        if (events & want_out) != 0 { revents |= want_out; }
                    } else { revents = 0x8; } // POLLNVAL
                    let mut eb = [0u8; 8];
                    eb[0..4].copy_from_slice(&fd.to_le_bytes());
                    eb[4..6].copy_from_slice(&events.to_le_bytes());
                    eb[6..8].copy_from_slice(&revents.to_le_bytes());
                    self.mem.write_bytes(e, &eb);
                    if revents != 0 { ready += 1; }
                }
                ready
            }
            SYS_PPOLL => {
                // ppoll(fds,nfds,timeout,sigmask)：同 poll（忽略超时精度）
                let nfds = a(1) as usize;
                if nfds == 0 { return 0; }
                let base = a(0);
                let mut ready: i64 = 0;
                for i in 0..nfds {
                    let e = base + (i as u64) * 8;
                    let b = self.mem.read_bytes(e, 8);
                    let fd = i32::from_le_bytes(b[0..4].try_into().unwrap());
                    let events = u16::from_le_bytes(b[4..6].try_into().unwrap());
                    let mut revents: u16 = 0;
                    if fd >= 0 {
                        let h = self.fdmap.get(&fd).copied().unwrap_or(fd);
                        let is_tty = unsafe { isatty(h) } == 1;
                        let mut has_input = false;
                        
                        if (events & 0x1) != 0 { revents |= 0x1; }
                        if (events & 0x4) != 0 { revents |= 0x4; }
                    } else { revents = 0x8; }
                    let mut eb = [0u8; 8];
                    eb[0..4].copy_from_slice(&fd.to_le_bytes());
                    eb[4..6].copy_from_slice(&events.to_le_bytes());
                    eb[6..8].copy_from_slice(&revents.to_le_bytes());
                    self.mem.write_bytes(e, &eb);
                    if revents != 0 { ready += 1; }
                }
                ready
            }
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
            115 => 0, // glibc 收尾调用，存根
            SYS_RSEQ => 0, // 293
            SYS_SET_TID_ADDRESS => 1, // tid = 1
            SYS_RT_SIGPROCMASK => 0,
            SYS_RT_SIGACTION => {
                // guest struct sigaction: [handler, flags, restorer, mask(16)]
                let sig = a(0) as usize;
                if a(1) != 0 && (1..=64).contains(&sig) {
                    let act = self.mem.read_bytes(a(1), 32);
                    let handler = u64::from_le_bytes(act[0..8].try_into().unwrap());
                    let restorer = u64::from_le_bytes(act[16..24].try_into().unwrap());
                    self.sigactions[sig] = handler;
                    self.restorers[sig] = restorer;
                }
                0
            }
            SYS_TGKILL => {
                let sig = a(2) as usize;
                let t = a(0) as u64;
                if t == self.pid {
                    let h = self.sigactions[sig];
                    if h != 0 {
                        self.deliver_signal(cpu, sig, h, self.restorers[sig], cpu.pc + 4);
                    }
                } else {
                    let mut s = self.shared.lock().unwrap();
                    if s.ppid.contains_key(&t) {
                        s.sigq.entry(t).or_default().push(sig);
                    } else {
                        return -3; // ESRCH
                    }
                }
                0
            }
            SYS_KILL => {
                let sig = a(1) as usize;
                let mut t = a(0) as i64;
                if t < 0 { t = -t; } // 进程组：按代表 pid 处理
                let t = t as u64;
                if t == self.pid {
                    let h = self.sigactions[sig];
                    if h != 0 {
                        self.deliver_signal(cpu, sig, h, self.restorers[sig], cpu.pc + 4);
                    }
                } else {
                    let mut s = self.shared.lock().unwrap();
                    if s.ppid.contains_key(&t) {
                        s.sigq.entry(t).or_default().push(sig);
                    } else {
                        return -3;
                    }
                }
                0
            }
            SYS_RT_SIGRETURN => self.sigreturn(cpu),
            SYS_IOCTL => {
                // 错误必须返回负数：guest 侧 glibc 靠 x0 < -4095 判错，正数会被当成成功
                if (unsafe { isatty(a(0) as i32) }) == 1 { 0 } else { -(ENOTTY as i64) }
            }
            SYS_GETPID => self.pid as i64,
            SYS_GETTID => if cpu.tid != 0 { cpu.tid as i64 } else { self.pid as i64 },
            SYS_SENDFILE_A64 | SYS_SENDFILE => {
                // sendfile(out=a0, in=a1, offset*=a2, count=a3)：pread + write 到宿主 fd
                let out = a(0) as i32;
                let inp = a(1) as i32;
                let mut off: i64 = if a(2) != 0 {
                    let b = self.mem.read_bytes(a(2), 8);
                    i64::from_le_bytes(b.try_into().unwrap())
                } else {
                    // NULL offset：用 in_fd 当前文件偏移
                    unsafe { lseek(inp, 0, 1 /*SEEK_CUR*/) }
                };
                let count = a(3) as usize;
                let mut buf = vec![0u8; count];
                let n = unsafe { pread(inp, buf.as_mut_ptr(), count, off) };
                if n <= 0 { return n as i64; }
                let w = unsafe { write(out, buf.as_ptr(), n as usize) } as i64;
                if w < 0 { return w; }
                if a(2) != 0 {
                    off += w;
                    self.mem.write_bytes(a(2), &off.to_le_bytes());
                } else {
                    // 推进 in_fd 文件偏移（NULL offset 语义）
                    unsafe { lseek(inp, off + w, 0 /*SEEK_SET*/) };
                }
                w
            }
            SYS_EXECVE => {
                // 读 path / argv / envp（guest 内存里的指针数组，NULL 结尾）
                let path = self.mem.read_cstr(a(0));
                let read_ptr_vec = |mem: &Memory, base: u64| -> Vec<String> {
                    let mut v = vec![];
                    if base == 0 { return v; }
                    let mut i = 0u64;
                    loop {
                        let p = u64::from_le_bytes(mem.read_bytes(base + i * 8, 8).try_into().unwrap());
                        if p == 0 { break; }
                        v.push(mem.read_cstr(p));
                        i += 1;
                    }
                    v
                };
                let argv = read_ptr_vec(&self.mem, a(1));
                let envp = read_ptr_vec(&self.mem, a(2));
                let hpath = self.host_path(&path);
                let elf = match std::fs::read(&hpath) {
                    Ok(b) => b,
                    Err(_) => return -2, // ENOENT
                };
                // 非 ELF（如文本脚本）：ENOEXEC，bash 收到后自动将其作为 shell 脚本执行
                if elf.len() < 4 || &elf[0..4] != b"\x7fELF" {
                    return -8;
                }
                // 新镜像：内存 + 栈 + auxv 全部重建（fds/sigactions 保留 = exec 语义）
                let np = Process::spawn_root(&elf, &argv, &envp, &self.root);
                self.mem = np.mem;
                self.brk = np.brk;
                self.mmap_top = np.mmap_top;
                self.vmas = np.vmas;
                self.entry = np.entry;
                self.stack_top = np.stack_top;
                // POSIX：exec 后已装信号处理器复位为默认；蹦床地址随旧镜像失效
                self.sigactions = [0; 65];
                self.restorers = [0; 65];
                // CPU 跳新入口（svc 已消费，pc 直接指向 entry；信号蹦床随镜像重建）
                cpu.x = [0; 31];
                cpu.q = [[0; 2]; 32];
                cpu.tpidr = 0; // 新镜像无 TLS：残留旧指针会指向未映射页
                cpu.pc = np.entry;
                cpu.sp = np.stack_top;
                cpu.exit_code = None;
                cpu.blocked = false;
                if std::env::var("VELA_SYSTRACE").is_ok() {
                    std::eprintln!("[execve] path={} entry={:#x} argv={:?}", path, np.entry, argv);
                }
                0
            }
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
            SYS_FCNTL => {
                // F_SETFL(4)：guest 设 O_NONBLOCK(0x800) 时记录（沙箱强制阻塞，recvfrom 模拟 EAGAIN）
                if a(1) == 4 {
                    if (a(2) as i64 & 0x800) != 0 { self.nb_fds.insert(a(0) as i32); }
                    else { self.nb_fds.remove(&(a(0) as i32)); }
                    0
                } else if a(1) == 0 || a(1) == 1030 {
                    // F_DUPFD / F_DUPFD_CLOEXEC：fdmap 表内复制
                    let mut g = 3i32;
                    while self.fdmap.contains_key(&g) { g += 1; }
                    let host = a(0) as i32;
                    self.fdmap.insert(g, host);
                    self.fds.entry(host).and_modify(|c| { *c += 1; }).or_insert(2);
                    { let mut s2 = self.shared.lock().unwrap(); *s2.host_refs.entry(host).or_insert(0) += 1; }
                    g as i64
                } else if a(1) == 1 || a(1) == 2 {
                    // F_GETFD / F_SETFD
                    if a(1) == 1 {
                        let r = unsafe { fcntl(a(0) as i32, 1, 0) };
                        if r >= 0 { r as i64 } else { -unsafe { *errno_ptr() } as i64 }
                    } else { 0 }
                } else if a(1) == 3 {
                    // F_GETFL
                    let r = unsafe { fcntl(a(0) as i32, 3, 0) };
                    if r >= 0 { r as i64 } else { -unsafe { *errno_ptr() } as i64 }
                } else {
                    0
                }
            }
            // ---- 网络：沙箱 poll/ppoll/recvmsg 不可靠；socket 强制阻塞（沙箱禁非阻塞 recv）----
            SYS_SOCKET => {
                let map: u64 = if cfg!(target_arch = "x86_64") { 41 } else { num };
                let want_nb = (a(1) as i64 & 0x800) != 0;
                let ty = a(1) as i64 & !0x80800; // 剥 SOCK_NONBLOCK|SOCK_CLOEXEC
                let r = unsafe { syscall(map as i64, a(0) as i64, ty, a(2) as i64) };
                if r >= 0 {
                    if want_nb { self.nb_fds.insert(r as i32); } else { self.nb_fds.remove(&(r as i32)); }
                }
                if std::env::var("VELA_NETTRACE").is_ok() { std::eprintln!("[net] socket dom={} type={:#x} -> {}", a(0), a(1), r); }
                r as i64
            }
            SYS_ACCEPT | SYS_ACCEPT4 => {
                let map: u64 = if cfg!(target_arch = "x86_64") { match num { SYS_ACCEPT=>43, SYS_ACCEPT4=>288, _=>num } } else { num };
                let mut ab = vec![0u8; 128];
                let mut alv: u32 = 128;
                let r = unsafe { syscall(map as i64, a(0) as i64, ab.as_mut_ptr() as i64, &alv as *const u32 as i64) };
                if r >= 0 {
                    let n = std::cmp::min(alv as usize, a(2) as usize);
                    if a(1) != 0 { self.mem.write_bytes(a(1), &ab[..n]); }
                    if a(2) != 0 { self.mem.write_bytes(a(2), &alv.to_le_bytes()); }
                }
                r as i64
            }
            SYS_CONNECT | SYS_BIND | SYS_LISTEN | SYS_SETSOCKOPT | SYS_GETSOCKOPT | SYS_SHUTDOWN => {
                let map: u64 = if cfg!(target_arch = "x86_64") {
                    match num { SYS_CONNECT=>42, SYS_BIND=>49, SYS_LISTEN=>50, SYS_SETSOCKOPT=>54, SYS_GETSOCKOPT=>55, SYS_SHUTDOWN=>48, _=>num }
                } else { num };
                let alen = a(2) as usize;
                let sbuf = self.mem.read_bytes(a(1), alen);
                let r = unsafe { syscall(map as i64, a(0) as i64, sbuf.as_ptr() as i64, alen as i64) };
                if std::env::var("VELA_NETTRACE").is_ok() { std::eprintln!("[net] connect/bind fd={} -> {}", a(0) as i32, r); }
                r as i64
            }
            SYS_GETSOCKNAME | SYS_GETPEERNAME => {
                let map: u64 = if cfg!(target_arch = "x86_64") { match num { SYS_GETSOCKNAME=>51, SYS_GETPEERNAME=>52, _=>num } } else { num };
                let mut sb = vec![0u8; 128];
                let mut alv: u32 = 128;
                let r = unsafe { syscall(map as i64, a(0) as i64, sb.as_mut_ptr() as i64, &alv as *const u32 as i64) };
                if r >= 0 {
                    let n = std::cmp::min(alv as usize, a(3) as usize);
                    self.mem.write_bytes(a(1), &sb[..n]);
                    self.mem.write_bytes(a(2), &alv.to_le_bytes());
                }
                r as i64
            }
            SYS_SENDTO => {
                let len = a(2) as usize;
                let buf = self.mem.read_bytes(a(1), len);
                let alen = a(5) as usize;
                let dst = if a(4) != 0 && alen > 0 { self.mem.read_bytes(a(4), alen) } else { vec![] };
                let r = unsafe { sendto(a(0) as i32, buf.as_ptr(), len, a(3) as i32,
                    if dst.is_empty() { std::ptr::null() } else { dst.as_ptr() }, alen as u32) };
                if std::env::var("VELA_NETTRACE").is_ok() { std::eprintln!("[net] sendto fd={} len={} -> {}", a(0) as i32, len, r); }
                r as i64
            }
            SYS_RECVFROM => {
                let len = a(2) as usize;
                let mut buf = vec![0u8; len];
                let mut ab = vec![0u8; 128];
                let mut alv: u32 = 128;
                // 非阻塞 socket（沙箱强制阻塞）：FIONREAD 判可用，无数据返回 EAGAIN
                if self.nb_fds.contains(&(a(0) as i32)) {
                    let mut avail: i32 = 0;
                    let ir = unsafe { syscall(29, a(0) as i64, 0x541B, &avail as *const i32 as i64) };
                    if ir != 0 || avail == 0 { return -11; }
                }
                let r = unsafe { recvfrom(a(0) as i32, buf.as_mut_ptr(), len, a(3) as i32,
                    if a(4) != 0 { ab.as_mut_ptr() } else { std::ptr::null_mut() },
                    if a(4) != 0 { &mut alv } else { std::ptr::null_mut() }) };
                if std::env::var("VELA_NETTRACE").is_ok() { std::eprintln!("[net] recvfrom fd={} -> {}", a(0) as i32, r); }
                if r > 0 {
                    self.mem.write_bytes(a(1), &buf[..r as usize]);
                    if a(4) != 0 { self.mem.write_bytes(a(4), &ab[..alv as usize]); }
                    if a(5) != 0 { self.mem.write_bytes(a(5), &alv.to_le_bytes()); }
                }
                r as i64
            }
            SYS_SENDMSG => {
                // 逐 iov 拼单缓冲 + libc sendto
                let gh = self.mem.read_bytes(a(1), 56);
                let g_iov = u64::from_le_bytes(gh[16..24].try_into().unwrap());
                let iovlen = u64::from_le_bytes(gh[24..32].try_into().unwrap()) as usize;
                let mut payload = vec![];
                for i in 0..iovlen {
                    let e = self.mem.read_bytes(g_iov + (i as u64) * 16, 16);
                    let b = u64::from_le_bytes(e[0..8].try_into().unwrap());
                    let l = u64::from_le_bytes(e[8..16].try_into().unwrap()) as usize;
                    if l > 0 { payload.extend_from_slice(&self.mem.read_bytes(b, l)); }
                }
                let gname = u64::from_le_bytes(gh[0..8].try_into().unwrap());
                let namelen = u32::from_le_bytes(gh[8..12].try_into().unwrap()) as usize;
                let dst = if gname != 0 && namelen > 0 { self.mem.read_bytes(gname, namelen) } else { vec![] };
                let r = unsafe { sendto(a(0) as i32, payload.as_ptr(), payload.len(), a(2) as i32,
                    if dst.is_empty() { std::ptr::null() } else { dst.as_ptr() }, namelen as u32) };
                if std::env::var("VELA_NETTRACE").is_ok() { std::eprintln!("[net] sendmsg fd={} -> {}", a(0) as i32, r); }
                r as i64
            }
            SYS_RECVMSG => {
                // glibc res_send：两段 iov（2B 长度头 + 数据）。整体阻塞 recvfrom 再填 iov
                let gh = self.mem.read_bytes(a(1), 56);
                let g_iov = u64::from_le_bytes(gh[16..24].try_into().unwrap());
                let iovlen = u64::from_le_bytes(gh[24..32].try_into().unwrap()) as usize;
                let gname = u64::from_le_bytes(gh[0..8].try_into().unwrap());
                if iovlen < 1 { return -1; }
                let e0 = self.mem.read_bytes(g_iov, 16);
                let h0 = u64::from_le_bytes(e0[8..16].try_into().unwrap()) as usize;
                let (b1, l1) = if iovlen >= 2 {
                    let e1 = self.mem.read_bytes(g_iov + 16, 16);
                    (u64::from_le_bytes(e1[0..8].try_into().unwrap()), u64::from_le_bytes(e1[8..16].try_into().unwrap()) as usize)
                } else { (0, 0) };
                let mut d = vec![0u8; 4096];
                let mut ab = vec![0u8; 128];
                let mut alv: u32 = 128;
                // 非阻塞 socket（沙箱强制阻塞）：MSG_DONTWAIT 试探，EAGAIN 后返回 -11
                if self.nb_fds.contains(&(a(0) as i32)) && (a(2) as i32 & 0x80) == 0 {
                    let probe = unsafe { recvfrom(a(0) as i32, d.as_mut_ptr(), 4096, a(2) as i32 | 0x80, ab.as_mut_ptr(), &mut alv) };
                    if probe < 0 { return -11; }
                    alv = 128;
                }
                let r = unsafe { recvfrom(a(0) as i32, d.as_mut_ptr(), 4096, a(2) as i32, ab.as_mut_ptr(), &mut alv) };
                if std::env::var("VELA_NETTRACE").is_ok() { std::eprintln!("[net] recvmsg fd={} -> {}", a(0) as i32, r); }
                if r > 0 && (r as usize) <= l1 {
                    let n = r as usize;
                    self.mem.write_bytes(g_iov, &(n as u16).to_be_bytes());
                    if h0 > 2 { self.mem.write_bytes(g_iov + 2, &vec![0u8; h0 - 2]); }
                    if b1 != 0 { self.mem.write_bytes(b1, &d[..n]); }
                    let mut gh_out = gh;
                    gh_out[8..12].copy_from_slice(&alv.to_le_bytes());
                    gh_out[48..52].copy_from_slice(&0u32.to_le_bytes());
                    self.mem.write_bytes(a(1), &gh_out);
                    if gname != 0 { self.mem.write_bytes(gname, &ab[..alv as usize]); }
                    (n + h0) as i64
                } else { r as i64 }
            }
            SYS_POLL_DUP | SYS_PPOLL => {
                // 沙箱 poll/ppoll 不可靠：用 FIONREAD 探测 socket 可读，短睡轮询直到有就绪或超时
                let nfds = a(1) as usize;
                if nfds == 0 || a(0) == 0 { return 0; }
                // timeout: POLL=a(2) ms；PPOLL=a(2) timespec {s64, n64}（-1 = 无限）
                let mut timeout_ms = if num == SYS_POLL_DUP { a(2) as i64 } else {
                    if a(2) == 0 { -1 } else {
                        let tv = self.mem.read_bytes(a(2), 16);
                        let sec = i64::from_le_bytes(tv[0..8].try_into().unwrap());
                        let nsec = i64::from_le_bytes(tv[8..16].try_into().unwrap());
                        if sec < 0 { -1 } else { sec * 1000 + nsec / 1_000_000 }
                    }
                };
                let out = self.mem.read_bytes(a(0), nfds * 8);
                let mut outbuf = out.clone();
                let mut slept: i64 = 0;
                loop {
                    let mut nready = 0i64;
                    for k in 0..nfds {
                        let e = &out[k * 8..k * 8 + 8];
                        let fd = i32::from_le_bytes(e[0..4].try_into().unwrap());
                        let events = i16::from_le_bytes(e[4..6].try_into().unwrap());
                        let mut revents: i16 = 0;
                        if fd > 2 {
                            let mut avail: i32 = 0;
                            let ir = unsafe { syscall(29, fd as i64, 0x541B, &avail as *const i32 as i64) }; // ioctl FIONREAD
                            if ir == 0 {
                                if (events & 0x1) != 0 && avail > 0 { revents |= 0x1; }
                                if (events & 0x4) != 0 { revents |= 0x4; } // POLLOUT：socket 总可写
                            } else {
                                // 非 socket（管道/设备）：保守按请求给
                                revents |= events & (0x1 | 0x4);
                            }
                        }
                        outbuf[k * 8 + 4..k * 8 + 6].copy_from_slice(&revents.to_le_bytes());
                        if revents != 0 { nready += 1; }
                    }
                    if nready > 0 { self.mem.write_bytes(a(0), &outbuf); return nready; }
                    if timeout_ms == 0 { return 0; }
                    if timeout_ms > 0 && slept >= timeout_ms { return 0; }
                    unsafe { syscall(35, 0i64, 10_000_000i64) }; // nanosleep 10ms
                    slept += 10;
                }
            }
            SYS_FUTEX => {
                // op 低 2 位：0=WAIT 1=WAKE；忽略 PRIVATE(128) 等高位
                let op = a(1) & 0x7f;
                let uaddr = a(0);
                match op {
                    // WAIT / WAIT_BITSET（bitset 版 glibc 用于 join/cond）
                    0 | 9 => {
                        // 已被唤醒 → 返回 0（阻塞重试的收尾）
                        if let Some(p) = self.futex_woken.iter().position(|t| *t == cpu.tid) {
                            self.futex_woken.remove(p);
                            return 0;
                        }
                        let cur = u32::from_le_bytes(self.mem.read_bytes(uaddr, 4).try_into().unwrap());
                        if std::env::var("VELA_SYSTRACE").is_ok() { std::eprintln!("[ret] futex op={} addr={:#x} val={:#x} cur={:#x} -> {}", op, uaddr, a(2), cur, if cur != a(2) as u32 {-11} else {0}); }
                        if cur != a(2) as u32 {
                            return -11; // EAGAIN
                        }
                        self.futexes.entry(uaddr).or_default().push(cpu.tid);
                        cpu.blocked = true;
                        0
                    }
                    // WAKE / WAKE_BITSET
                    1 | 10 => {
                        if std::env::var("VELA_SYSTRACE").is_ok() { std::eprintln!("[ret] futex op={} addr={:#x} val={} cur={:#x} -> WAKE", op, uaddr, a(2), u32::from_le_bytes(self.mem.read_bytes(uaddr,4).try_into().unwrap())); }
                        let n = a(2) as usize;
                        let mut woke = 0;
                        if let Some(q) = self.futexes.get_mut(&uaddr) {
                            while woke < n && !q.is_empty() {
                                let t = q.remove(0);
                                self.futex_woken.push(t);
                                woke += 1;
                            }
                        }
                        woke as i64
                    }
                    _ => 0,
                }
            }
            SYS_DUP | SYS_DUP3 => {
                let fd = a(0) as i32;
                let newfd = a(1) as i32;
                if std::env::var("VELA_SYSTRACE").is_ok() { std::eprintln!("[dup] pid={} num={} op={} old={} new={} x=[{:02x},{:02x},{:02x},..x8={:02x} x19={:02x} lr={:x} pc={:x}]", self.pid, num, if num==SYS_DUP3 {"dup3"} else {"dup"}, fd, newfd, cpu.x[0], cpu.x[1], cpu.x[2], cpu.x[8], cpu.x[19], cpu.x[30], cpu.pc); }
                let dbg_fd = unsafe { fcntl(fd, 3, 0) };
                if std::env::var("VELA_SYSTRACE").is_ok() { std::eprintln!("[dup] F_GETFL({})={}", fd, dbg_fd); }
                // 宿主可能禁指定号 dup：fdmap 表内模拟
                let host = match self.fdmap.get(&fd) { Some(h) => *h, None => fd };
                let mut r: i32;
                if num == SYS_DUP3 && newfd >= 0 {
                    if newfd < 3 {
                        // std fd 重定向：映射到新 host（原 std 保留在 fds 引用外）
                        self.fdmap.insert(newfd, host);
                        self.fds.entry(host).and_modify(|c| { *c += 1; }).or_insert(2);
                        { let mut s2 = self.shared.lock().unwrap(); *s2.host_refs.entry(host).or_insert(0) += 1; }
                        r = newfd;
                    } else if let Some(oldh) = self.fdmap.get(&newfd) {
                        let oldh = *oldh;
                        self.fds.entry(oldh).and_modify(|c| { *c = c.saturating_sub(1); });
                        self.fdmap.remove(&newfd);
                    }
                    self.fdmap.insert(newfd, host);
                    self.fds.entry(host).and_modify(|c| { *c += 1; }).or_insert(2);
                    { let mut s2 = self.shared.lock().unwrap(); *s2.host_refs.entry(host).or_insert(0) += 1; }
                    r = newfd;
                } else {
                    let mut g = 3i32;
                    while self.fdmap.contains_key(&g) { g += 1; }
                    self.fdmap.insert(g, host);
                    self.fds.entry(host).and_modify(|c| { *c += 1; }).or_insert(2);
                    { let mut s2 = self.shared.lock().unwrap(); *s2.host_refs.entry(host).or_insert(0) += 1; }
                    r = g;
                }
                let _ = host;
                if r >= 0 {
                    self.fds.insert(host, self.fds.get(&host).copied().unwrap_or(1).max(1));
                    if self.pipes.contains(&host) { self.pipes.insert(host); }
                }
                r as i64
            }
            SYS_STATX => ENOSYS, // glibc/musl 收到 ENOSYS 会回退到 fstat/stat
            SYS_GETDENTS64 => {
                // guest fd → 宿主 fd（不能拿 guest fd 直接 syscall）
                let hfd = if a(0) > 2 { self.fdmap.get(&(a(0) as i32)).copied().unwrap_or(a(0) as i32) } else { a(0) as i32 };
                if hfd > 2 {
                    // 判断是否 /proc 句柄：通过 /proc/self/fd 链接目标
                    let tgt = std::fs::read_link(format!("/proc/self/fd/{}", hfd)).unwrap_or_default();
                    let ts = tgt.to_string_lossy().to_string();
                    if ts.contains("/proc/") { self.refresh_proc(); }
                }
                // 不能把 guest 地址直接当宿主指针；先读进宿主缓冲再拷回 guest
                let len = (a(2) as usize).min(1 << 20);
                let mut buf = vec![0u8; len];
                let r = unsafe { syscall(HOST_GETDENTS64, hfd as i64, buf.as_mut_ptr() as i64, len as i64) } as i64;
                if r > 0 {
                    self.mem.write_bytes(a(1), &buf[..r as usize]);
                }
                r
            }
            SYS_READV => {
                let fd = a(0) as i32;
                let mut total = 0i64;
                let cnt = a(2) as usize;
                for i in 0..cnt {
                    let iov = a(1) + (i as u64) * 16;
                    let b = self.mem.read_bytes(iov, 16);
                    let base = u64::from_le_bytes(b[0..8].try_into().unwrap());
                    let len = u64::from_le_bytes(b[8..16].try_into().unwrap()) as usize;
                    let mut buf = vec![0u8; len];
                    let r = unsafe { read(fd, buf.as_mut_ptr(), len) };
                    if r < 0 {
                        return r as i64;
                    }
                    if r == 0 {
                        break;
                    }
                    self.mem.write_bytes(base, &buf[..r as usize]);
                    total += r as i64;
                }
                total
            }
            SYS_FACCESSAT => {
                let path = self.mem.read_cstr(a(1));
                let hpath = self.host_path(&path);
                if std::path::Path::new(&hpath).exists() {
                    0
                } else {
                    ENOENT
                }
            }
            SYS_FSTAT | SYS_NEWFSTATAT => {
                // 真实 fstat：宿主拿 stat，重排成 aarch64 布局交给 guest。
                let (fd, addr, pathaddr) = if num == SYS_FSTAT {
                    (a(0) as i32, a(1), 0u64)
                } else {
                    (a(0) as i32, a(2), a(1))
                };
                let fd = if pathaddr != 0 {
                    // newfstatat 带路径：AT_FDCWD(-100) 或 dirfd + 相对路径
                    { let _p = self.mem.read_cstr(a(1)); if _p.starts_with("/proc") { self.refresh_proc(); } }
                    let gpath = self.mem.read_cstr(pathaddr);
                    if gpath.is_empty() {
                        fd
                    } else {
                        let hpath = self.host_path(&gpath);
                        let mut cp = hpath.into_bytes();
                        cp.push(0);
                        let nfd = unsafe { open(cp.as_ptr().cast(), 0 /* O_RDONLY */) };
                        if nfd < 0 {
                            return ENOENT;
                        }
                        // 打开即用即关
                        let mut h = vec![0u8; 256];
                        let r = unsafe { fstat(nfd, h.as_mut_ptr()) };
                        unsafe { close(nfd) };
                        if r != 0 {
                            return EBADF;
                        }
                        let g = stat_host_to_guest(&h);
                        self.mem.write_bytes(addr, &g);
                        return 0;
                    }
                } else {
                    fd
                };
                let mut h = vec![0u8; 256];
                let r = unsafe { fstat(fd, h.as_mut_ptr()) };
                if r != 0 {
                    return EBADF;
                }
                let g = stat_host_to_guest(&h);
                self.mem.write_bytes(addr, &g);
                if std::env::var("VELA_SYSTRACE").is_ok() { std::eprintln!("[ret] fstat fd={} r={} dev={} ino={:#x} mode={:#o}", fd, r, g[0], u64::from_le_bytes(g[8..16].try_into().unwrap()), u64::from_le_bytes(g[16..24].try_into().unwrap())); }
                0
            }
            SYS_READLINKAT => {
                // /proc/self/exe → 宿主侧真实 ELF 路径（glibc _dl_get_origin 断言首字节为 '/'）
                let path = self.mem.read_cstr(a(1));
                let target = if path == "/proc/self/exe" {
                    if !self.exe_host_path.is_empty() {
                        self.exe_host_path.clone()
                    } else {
                        std::env::current_exe()
                            .map(|p| p.to_string_lossy().into_owned())
                            .unwrap_or_else(|_| "/proc/self/exe".to_string())
                    }
                } else {
                    String::new()
                };
                if std::env::var("VELA_SYSTRACE").is_ok() {
                    std::eprintln!("READLINKAT path={} target={} ret", path, target);
                }
                if target.is_empty() {
                    // 非符号链接返回 EINVAL（glibc realpath 检查 errno==EINVAL 才继续）
                    let hp = self.host_path(&path);
                    if std::path::Path::new(&hp).symlink_metadata().is_ok() { EINVAL } else { ENOENT }
                } else {
                    let n = (a(3) as usize).min(target.len());
                    self.mem.write_bytes(a(2), &target.as_bytes()[..n]);
                    n as i64
                }
            }
            SYS_CHDIR => {
                let gpath = self.mem.read_cstr(a(0));
                let mut gc = gpath.clone();
                if gc.starts_with('~') { /* 不支持 ~ */ }
                let mut joined = if gc.starts_with('/') { gc.clone() } else {
                    let base = self.cwd.trim_end_matches('/').to_string();
                    if base.is_empty() { gc.clone() } else { format!("{}/{}", base, gc) }
                };
                // 规整 . 和 ..
                let mut parts: Vec<&str> = vec![];
                for seg in joined.split('/') {
                    match seg {
                        "" | "." => {},
                        ".." => { parts.pop(); },
                        s => parts.push(s),
                    }
                }
                joined = format!("/{}", parts.join("/"));
                let hp = self.host_path(&joined);
                match std::fs::read_dir(&hp) {
                    Ok(_) => { self.cwd = joined; 0 }
                    Err(e) => { eprintln!("[chdir] {}: {}", joined, e); -e.raw_os_error().unwrap_or(2) as i64 }
                }
            }
            155 => { 0 } // setrlimit
            439 => {
                // faccessat2: 按 faccessat 处理
                let path = self.mem.read_cstr(a(1));
                let hpath = self.host_path(&path);
                if std::path::Path::new(&hpath).exists() { 0 } else { ENOENT }
            }
            169 => {
                // reboot（glibc 某些路径探测）；成功返回 0
                0
            }
            168 => {
                // sched_getaffinity：全 4 核掩码
                let n = (a(2) as usize).min(8);
                if n >= 8 { self.mem.write_bytes(a(1), &[0x0f, 0, 0, 0, 0, 0, 0, 0]); }
                8
            }
            SYS_GETCWD => {
                // Linux 语义：成功返回拷贝的字节数（含 NUL），不是缓冲区指针
                if std::env::var("VELA_TRACE").is_ok() { eprintln!("[getcwd] cwd={:?}", self.cwd); }
                let s = format!("{}\0", self.cwd);
                self.mem.write_bytes(a(0), s.as_bytes());
                s.len() as i64
            }
            // —— sched 系桩：musl pthread_create 前会查 scheduler，返回 SCHED_OTHER(0) 即可 ——
            120 => 0, // sched_getscheduler -> SCHED_OTHER
            121 => 0, // sched_setscheduler -> 成功
            122 | 123 | 124 | 125 | 126 | 127 => 0, // sched_get/param/nice 等
            132 => 0, // sched_get_priority_max -> 0
            133 => 0, // sched_get_priority_min -> 0
            _ => {
                eprintln!("[vela-kernel] unimplemented syscall {} at pc={:#x}", num, cpu.pc);
                EINVAL
            }
        }
        }
    }
}

// getrandom(3) 在 bionic(Android) 不存在，改用 getrandom(2) syscall，失败回退 /dev/urandom
fn fill_random(buf: &mut [u8]) {
    let r = unsafe { getrandom(buf.as_mut_ptr(), buf.len(), 0) };
    if r == buf.len() as isize {
        return;
    }
    if let Ok(mut f) = std::fs::File::open("/dev/urandom") {
        use std::io::Read;
        let _ = f.read_exact(buf);
    }
}

fn rand_bytes() -> [u8; 16] {
    let mut b = [0u8; 16];
    fill_random(&mut b);
    b
}

fn rand_bytes_n(n: usize) -> Vec<u8> {
    let mut b = vec![0u8; n];
    fill_random(&mut b);
    b
}
