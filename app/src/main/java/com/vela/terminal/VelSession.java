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

    public VelSession(String[] cmd, String cwd, String[] env, Listener l) {
        this.listener = l;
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
        }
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
