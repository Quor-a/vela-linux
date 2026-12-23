# Vela Linux Runtime — 架构文档

目标：在 Android App 进程内（无需 root）运行未修改的 ARM64 Linux 用户态程序，
为 guest 程序提供 root 等级的环境体验。

## 核心思路

1. **不向 Android 内核索取权限**。整个 Linux 环境跑在 App 进程内部：
   - 一个 **用户态内核（kernel crate）** 实现 Linux 系统调用语义、进程管理、
     文件系统视图、namespace 模拟。guest 看到的 UID 0、chown、mount 都是
     用户态内核模拟的——对内是"真 root"，对外只是一个普通 App。
2. **CPU 引擎（cpu crate）**。guest 程序是未修改的 aarch64 ELF：
   - M1：**解释器** —— 逐条解码执行 ARM64 指令（本里程碑）。
   - M2：**Tier 1 翻译器** —— 把热路径的 ARM64 基本块翻译成宿主 ARM64 代码，
     翻译不了的指令回退到解释器。
   - Android 数据目录禁止 `exec()`，翻译/解释执行天然绕开该限制；
     guest 进程是用户态内核里的对象，不是真实子进程，也不受 phantom
     process killer 影响。
3. **SELinux 对策**。App 进程自身仍是 Android 的 `untrusted_app` 域，
   受 SELinux 约束——我们从不违反它；guest 内部的权限模型完全由用户态内核
   自主定义，因此 guest 内可以呈现任何权限，而宿主侧始终合规。

## 模块

```
crates/
├── cpu/      ARM64 解释器：寄存器堆、NZCV、取指/解码/执行循环。
│             内存读写通过 kernel 提供的 GuestMem（带越界检查）。
├── kernel/   ELF64 加载器（静态 aarch64）、栈/auxv 构造、brk/mmap
│             内存管理、syscall 分发（write/exit/brk/mmap/openat/...）。
│             后续：进程表 + 上下文切换（多 guest 进程）、文件系统重定向、
│             seccomp-free namespace 模拟、fd 表。
└── runtime/  宿主运行时。桌面端为 CLI（开发调试用），
              最终形态是 Android 的 JNI 接口（libvela.so）。
```

## 内存布局（guest 视角，单进程）

```
0x0000_0000_0000_0000  NULL 保护页
0x0000_0000_4000_0000  ELF 加载基址（PIE 基址）
0x0000_0004_0000_0000  brk 起点
0x0000_0007_f000_0000  mmap 区（向下生长）
0x0000_0007_ffff_0000  栈顶（向下生长）
```

实现上 guest 物理内存 = 宿主侧一块连续 mmap 区域 + 偏移映射；
越界读写由 GuestMem 拦截并报错（后续接 SIGSEGV 语义）。

## 里程碑

- [x] M0 项目骨架
- [ ] M1 解释器 + 静态 aarch64 hello world 跑通
- [ ] M2 覆盖 busybox 级指令集与 syscall（openat/fstat/clone...）
- [ ] M3 多进程（clone/fork 模拟）、信号、伪终端
- [ ] M4 Tier1 块翻译器
- [ ] M5 Android JNI 运行时 + APK
