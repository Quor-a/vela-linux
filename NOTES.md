
## 多进程里程碑（2026-12-24，commit 3d61cde，fork_test 对拍 MATCH）
- clone(220)：深拷贝内存 = fork；CLONE_VM/FS → -38（线程暂不支持）。子进程快照 pc=svc+4、x0=0。
- wait4(260)：无子可收 → cpu.blocked 让出；退出码经 Arc<Mutex<ProcShared{next_pid,exits}>> 共享表；wait 状态字节序 = code<<8。
- pipe2(59)：管道建 O_NONBLOCK；READ/WRITE 宿主返回 -1 且 TLS errno==11 → blocked 让出，pc 停在 svc 重试；svc 处 blocked 时不得写 x0（glibc 返回 -1+errno，不是负 errno）。
- 宿主 fd 引用计数：fork 时父+子各 +1，归零才真 close（否则父 close 杀死子进程的 fd → EBADF）。
- 运行时：协作轮转队列（remove(0)/push 回尾）；子进程入队算"有进展"，否则 fork+阻塞被误判死锁。
- 已知问题：动态 glibc 在最小 rootfs（仅 ld-linux+libc）下 ld.so _dl_map_object_deps assert，待查（历史 rootfs 已清理，无法对照）。
- 下一步：CLONE_VM 真线程、execve、SIGCHLD/信号与多进程交互。

## execve + 跨进程信号（2026-12-24，commit c6ca2ba/50f1e47，对拍 MATCH）
- execve(221)：spawn_root 重建镜像（内存/栈/auxv），fds 保留、sigactions/restorers 复位（POSIX）；CPU 原地跳 entry，无需运行时介入。注意 qemu-user 无 binfmt 时 guest 内 execve guest 二进制必失败（-1），vela 反而能跑。
- 跨进程信号：ProcShared 加 sigq(pid→Vec<sig>) + ppid 表；kill(129)/tgkill(131) 对他进程入队，子进程退出自动给父发 SIGCHLD；接收方在 syscall() 入口轮询。
- 三个坑：① 一次边界只投一个带 handler 的信号（嵌套帧被 sigreturn 顶掉）；② syscall() 入口在 rt_sigreturn(139) 期间不得投递——嵌套帧会覆盖待恢复 ucontext 的 pc（表现为跳 0x40000008 蹦床页+8 炸）；③ 边界投递恢复点=svc 本身（重启语义，否则 waitpid 被"中断"跳过、st=0），tgkill 自投递=svc+4。
- 投递后必须立即 return，不得让被覆盖 x0-x2 的当前 syscall 继续执行。
