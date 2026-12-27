package com.vela.terminal;

import android.content.Context;

import java.io.File;
import java.io.FileInputStream;
import java.io.FileOutputStream;
import java.io.InputStream;
import java.net.HttpURLConnection;
import java.net.URL;

/**
 * rootfs 启动与发行版管理：从旧 MainActivity 抽出的无 UI 逻辑（解包、校验、下载、重建）。
 * UI 由新的 Kotlin MainActivity 驱动。
 */
public final class VelaBoot {

    /** {id, 显示名, 大小提示, 下载 URL} */
    public static final String[][] DISTROS = {
        {"vela", "Vela 内置（python3.12 全家桶）", "内置", ""},
        {"alpine", "Alpine Linux 3.24", "4.2MB", "https://gh-proxy.com/https://github.com/Quor-a/vela-distros/releases/download/v1/alpine.tar.gz"},
        {"ubuntu", "Ubuntu 24.04 LTS", "30MB", "https://gh-proxy.com/https://github.com/Quor-a/vela-distros/releases/download/v1/ubuntu.tar.gz"},
        {"debian", "Debian 13 (trixie)", "116MB", "https://gh-proxy.com/https://github.com/Quor-a/vela-distros/releases/download/v1/debian.tar.gz"},
    };

    public final String bootStat = "";
    public final File rootfsDir;
    public final File binDir;

    private final Context ctx;

    public VelaBoot(Context ctx) {
        this.ctx = ctx.getApplicationContext();
        this.rootfsDir = new File(this.ctx.getFilesDir(), "rootfs");
        this.binDir = new File(this.ctx.getApplicationInfo().nativeLibraryDir);
    }

    /** 确保 rootfs 就绪（自愈式：关键文件缺失就重解压）。返回状态描述。 */
    public String ensureRootfs() {
        String ver = "0.9.25";
        File marker = new File(ctx.getFilesDir(), ".vela_version");
        String stat;
        boolean need = !marker.exists() || !new File(rootfsDir, "bin/vsh").exists();
        String distro = readDistro();
        if ("vela".equals(distro)) {
            File pyChk = new File(rootfsDir, "usr/bin/python3.12");
            if (!pyChk.exists() || pyChk.length() < 1000000) need = true;
        }
        if (!need) return "rootfs 复用";
        try {
            InputStream in = ctx.getAssets().open("rootfs.tar.gz");
            java.util.zip.GZIPInputStream gz = new java.util.zip.GZIPInputStream(in, 65536);
            int[] s = untar(gz, rootfsDir);
            gz.close();
            if (!new File(rootfsDir, "bin/vsh").exists())
                throw new RuntimeException("解压完成但 rootfs/bin/vsh 不存在（entries=" + s[0] + " files=" + s[1] + "）");
            writeAll(marker, ver.getBytes("UTF-8"));
            chmodR(rootfsDir);
            File b = new File(binDir, "libvela.so");
            if (b.exists()) b.setExecutable(true, false);
            stat = "rootfs 解压 OK entries=" + s[0] + " files=" + s[1];
        } catch (Exception e) {
            stat = "rootfs 解压失败: " + e;
        }
        return stat;
    }

    public String readDistro() {
        try {
            File f = new File(ctx.getFilesDir(), ".vela_distro");
            if (!f.exists()) return "vela";
            String s = new String(readAll(new FileInputStream(f)), "UTF-8").trim();
            return s.isEmpty() ? "vela" : s;
        } catch (Exception e) {
            return "vela";
        }
    }

    public void writeDistro(String id) throws Exception {
        writeAll(new File(ctx.getFilesDir(), ".vela_distro"), id.getBytes("UTF-8"));
    }

    /** 删除当前 rootfs 并从 tar.gz 重建；src=null 时用 assets 内置包。返回状态描述。 */
    public String rebuildRootfs(String id, String src) throws Exception {
        File files = ctx.getFilesDir();
        deleteR(rootfsDir);
        new File(files, ".vela_version").delete();
        InputStream in;
        if (src == null) in = ctx.getAssets().open("rootfs.tar.gz");
        else in = new FileInputStream(src);
        java.util.zip.GZIPInputStream gz = new java.util.zip.GZIPInputStream(in, 65536);
        int[] stat = untar(gz, rootfsDir);
        gz.close();
        if (!new File(rootfsDir, "bin/vsh").exists())
            throw new RuntimeException("解压完成但 bin/vsh 不存在 entries=" + stat[0]);
        chmodR(rootfsDir);
        File b = new File(binDir, "libvela.so");
        if (b.exists()) b.setExecutable(true, false);
        return "rootfs[" + id + "] 解压 OK entries=" + stat[0] + " files=" + stat[1];
    }

    /** 下载发行版包（带缓存）；下载进度经 progress 回调（0-100 或 -1 表示字节未知）。 */
    public String downloadDistro(String id, Progress progress) throws Exception {
        String url = "";
        for (String[] d : DISTROS) if (d[0].equals(id)) url = d[3];
        if (url.isEmpty()) throw new RuntimeException("发行版 " + id + " 无下载地址");
        File cf = new File(ctx.getFilesDir(), "distros/" + id + ".tar.gz");
        if (cf.exists() && cf.length() > 100000) return cf.getAbsolutePath();
        new File(cf.getParent()).mkdirs();
        HttpURLConnection c = (HttpURLConnection) new URL(url).openConnection();
        c.setConnectTimeout(30000);
        c.setReadTimeout(60000);
        c.connect();
        if (c.getResponseCode() != 200) throw new RuntimeException("HTTP " + c.getResponseCode());
        long total = c.getContentLength();
        InputStream in = new java.io.BufferedInputStream(c.getInputStream(), 65536);
        FileOutputStream fo = new FileOutputStream(cf);
        long got = 0;
        byte[] b = new byte[65536];
        int n;
        long lastPct = -1;
        while ((n = in.read(b)) > 0) {
            fo.write(b, 0, n);
            got += n;
            long pct = total > 0 ? got * 100 / total : got / 100000;
            if (pct != lastPct) {
                lastPct = pct;
                if (progress != null) progress.onProgress(pct, got);
            }
        }
        fo.close();
        in.close();
        c.disconnect();
        if (cf.length() < 100000) throw new RuntimeException("下载不完整 " + cf.length());
        return cf.getAbsolutePath();
    }

    public interface Progress {
        void onProgress(long pct, long bytes);
    }

    // ---- 以下为旧 MainActivity 的解包工具，原样保留 ----

    static void deleteR(File f) {
        if (f == null || !f.exists()) return;
        File[] ch = f.listFiles();
        if (ch != null) for (File c : ch) deleteR(c);
        f.delete();
    }

    static byte[] readAll(InputStream in) throws Exception {
        java.io.ByteArrayOutputStream o = new java.io.ByteArrayOutputStream();
        byte[] b = new byte[8192];
        int n;
        while ((n = in.read(b)) > 0) o.write(b, 0, n);
        in.close();
        return o.toByteArray();
    }

    static void writeAll(File f, byte[] d) throws Exception {
        FileOutputStream o = new FileOutputStream(f);
        o.write(d);
        o.close();
    }

    /** 极简 ustar 解包（普通文件/目录/symlink） */
    static int[] untar(InputStream in, File dest) throws Exception {
        int entries = 0, files = 0;
        byte[] h = new byte[512];
        int zeroBlocks = 0;
        while (true) {
            int off = 0;
            while (off < 512) {
                int n = in.read(h, off, 512 - off);
                if (n < 0) return new int[]{entries, files};
                off += n;
            }
            boolean allZero = true;
            for (byte x : h) if (x != 0) { allZero = false; break; }
            if (allZero) {
                if (++zeroBlocks >= 2) return new int[]{entries, files};
                continue;
            }
            zeroBlocks = 0;
            String name = new String(h, 0, 100).trim();
            if (name.isEmpty()) continue;
            entries++;
            if (h[257] == 'u' && h[258] == 's') {
                String prefix = new String(h, 345, 155).trim();
                if (!prefix.isEmpty()) name = prefix + "/" + name;
            }
            long size = 0;
            for (int i = 0; i < 12; i++) {
                byte c = h[124 + i];
                if (c >= '0' && c <= '7') size = size * 8 + (c - '0');
            }
            char type = (h[156] == 0) ? '0' : (char) h[156];
            if (type == '5' || name.endsWith("/")) {
                new File(dest, name).mkdirs();
                continue;
            }
            if (type == '2') {
                String link = new String(h, 157, 100).trim();
                File out = new File(dest, name);
                File p = out.getParentFile();
                if (p != null) p.mkdirs();
                out.delete();
                try {
                    android.system.Os.symlink(link, out.getAbsolutePath());
                } catch (Throwable t) {
                    files--;
                }
                skipPad(in, size);
                skipPad(in, ((size + 511) / 512) * 512 - size);
                continue;
            }
            if (type != '0' && type != '7') {
                File p = new File(dest, name).getParentFile();
                if (p != null) p.mkdirs();
                skipPad(in, size);
                skipPad(in, ((size + 511) / 512) * 512 - size);
                continue;
            }
            File out = new File(dest, name);
            File parent = out.getParentFile();
            if (parent != null) parent.mkdirs();
            files++;
            FileOutputStream fo = new FileOutputStream(out);
            byte[] buf = new byte[65536];
            long left = size;
            while (left > 0) {
                int want = (int) Math.min(buf.length, left);
                int r = in.read(buf, 0, want);
                if (r < 0) break;
                fo.write(buf, 0, r);
                left -= r;
            }
            fo.close();
            skipPad(in, ((size + 511) / 512) * 512 - size);
        }
    }

    static void skipPad(InputStream in, long n) throws Exception {
        byte[] d = new byte[4096];
        while (n > 0) {
            int want = (int) Math.min(d.length, n);
            int r = in.read(d, 0, want);
            if (r < 0) break;
            n -= r;
        }
    }

    static void chmodR(File f) {
        if (f == null || !f.exists()) return;
        if (f.isDirectory()) {
            f.setExecutable(true, false);
            File[] ch = f.listFiles();
            if (ch != null) for (File c : ch) chmodR(c);
            return;
        }
        String n = f.getName();
        if (n.equals("busybox") || n.equals("vsh") || n.equals("sh") || n.equals("bash")
            || n.equals("vpkg") || n.equals("distro") || n.endsWith(".so") || n.endsWith(".so.1")) {
            f.setExecutable(true, false);
        }
    }
}
