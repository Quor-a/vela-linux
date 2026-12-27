package com.vela.terminal;

import java.io.*;

/** 终端会话：把 vela 进程的 stdin/stdout 接入 parser/screen。 */
public class VelSession {
    public final TermScreen screen;
    public final AnsiParser parser;
    private OutputStream stdin;
    private Process proc;
    private Thread reader;
    private final java.util.ArrayDeque<byte[]> queue = new java.util.ArrayDeque<>();
    private final Object lock = new Object();
    public interface Listener { void onData(); }
    private Listener listener;
    private final android.os.Handler ui = new android.os.Handler(android.os.Looper.getMainLooper());

    public VelSession(String[] cmd, String cwd, String[] env, Listener l) { this(cmd, cwd, env, l, null); }
    public VelSession(String[] cmd, String cwd, String[] env, Listener l, String initNote) {
        this.listener = l;
        if (initNote != null) synchronized (lock) { queue.add((initNote + "\r\n").getBytes()); }
        screen = new TermScreen(80, 24);
        parser = new AnsiParser(screen, () -> {}, t -> {});
        parser.setReply(this::write);
        try {
            ProcessBuilder pb = new ProcessBuilder(cmd);
            pb.redirectErrorStream(true);
            if (cwd != null) pb.directory(new File(cwd));
            if (env != null) pb.environment().putAll(java.util.Arrays.stream(env)
                .filter(s -> s.contains("=")).collect(java.util.stream.Collectors.toMap(
                    s -> s.substring(0, s.indexOf('=')), s -> s.substring(s.indexOf('=') + 1))));
            proc = pb.start();
            stdin = proc.getOutputStream();
        } catch (Exception e) {
            throw new RuntimeException("session start: " + e, e);
        }
        reader = new Thread(this::readLoop, "vela-out");
        reader.setDaemon(true);
        reader.start();
    }

    public void setListener(Listener l) { synchronized (VelSession.this) { listener = l; } }

    private void readLoop() {
        InputStream in = proc.getInputStream();
        byte[] buf = new byte[8192];
        try {
            int n;
            while ((n = in.read(buf)) > 0) {
                byte[] chunk = new byte[n];
                System.arraycopy(buf, 0, chunk, 0, n);
                synchronized (lock) { queue.add(chunk); }
                ui.post(() -> { Listener L; synchronized (VelSession.this) { L = listener; } if (L != null) L.onData(); });
            }
        } catch (IOException ignored) {
        } finally {
            synchronized (this) { ended = true; }
        }
        // 进程退出/崩溃提示（黑屏定位：有此行=进程结束，无此行=进程卡住没输出）
        byte[] msg = ("\r\n[vela 进程已退出 code=" + exitCode() + "]\r\n").getBytes();
        synchronized (lock) { queue.add(msg); }
        ui.post(() -> { Listener L; synchronized (VelSession.this) { L = listener; } if (L != null) L.onData(); });
    }

    public boolean ended = false;

    /** 进程是否已结束（读线程停了）；feeder 据此结束 native 流。 */
    public synchronized boolean isEnded() { return ended; }

    /** 从输出队列取最多 buf.length 字节；无数据返回 0，读线程已退出且队列空返回 -1。 */
    public int take(byte[] buf) {
        int got = 0;
        while (got < buf.length) {
            byte[] chunk;
            synchronized (lock) { chunk = queue.poll(); }
            if (chunk == null) break;
            int n = Math.min(buf.length - got, chunk.length);
            System.arraycopy(chunk, 0, buf, got, n);
            got += n;
        }
        if (got > 0) return got;
        return isEnded() ? -1 : 0;
    }

    /** 写入原始字节到进程 stdin（VtSession writer 线程用）。 */
    public void writeBytes(byte[] b) {
        try {
            stdin.write(b);
            stdin.flush();
        } catch (IOException ignored) {}
    }

    /** 等待进程退出，返回 exit code（异常时返回 -1）。 */
    public int waitFor() {
        try { return proc.waitFor(); } catch (Exception e) { return -1; }
    }

    private String exitCode() {
        try { return String.valueOf(proc.exitValue()); } catch (Exception e) { return "still-alive"; }
    }

    /** 在 UI 线程回调里调用：消费所有缓冲输出 */
    public void drain() {
        while (true) {
            byte[] chunk;
            synchronized (lock) { chunk = queue.poll(); }
            if (chunk == null) break;
            parser.feed(chunk, chunk.length);
        }
    }

    /** 在 UI 端直接往屏幕塞一行本地提示（不经进程） */
    public void localNote(String s) {
        byte[] b = (s + "\r\n").getBytes();
        synchronized (lock) { queue.add(b); }
        ui.post(() -> { Listener L; synchronized (VelSession.this) { L = listener; } if (L != null) L.onData(); });
    }

    public void write(String s) {
        try {
            stdin.write(s.getBytes("UTF-8"));
            stdin.flush();
        } catch (IOException ignored) {}
    }

    public void destroy() {
        try { proc.destroy(); } catch (Exception ignored) {}
    }

    public boolean alive() {
        try { proc.exitValue(); return false; } catch (Exception e) { return true; }
    }
}
