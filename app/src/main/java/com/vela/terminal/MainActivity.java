package com.vela.terminal;

import android.app.Activity;
import android.app.AlertDialog;
import android.graphics.Color;
import android.os.Bundle;
import android.view.Gravity;
import android.view.KeyEvent;
import android.view.View;
import android.view.ViewGroup;

import android.widget.EditText;
import android.widget.HorizontalScrollView;
import android.widget.LinearLayout;
import java.io.File;
import java.io.FileInputStream;
import java.io.FileOutputStream;
import java.io.InputStream;
import java.util.ArrayList;

public class MainActivity extends Activity {
    private VelTermView term;
    private LinearLayout tabBar;
    private HorizontalScrollView tabScroll;
    private final ArrayList<VelSession> sessions = new ArrayList<>();
    private int current = -1;
    private android.widget.TextView ctrlBtn;
    private boolean ctrlOn = false;
    private String rootfsDir;
    private String binDir;

    @Override
    protected void onCreate(Bundle savedInstanceState) {
        super.onCreate(savedInstanceState);
        term = new VelTermView(this);

        // 首次启动：解压 rootfs
        bootstrap();

        float dp = getResources().getDisplayMetrics().density;

        // 顶部标签栏
        tabBar = new LinearLayout(this);
        tabBar.setOrientation(LinearLayout.HORIZONTAL);
        tabBar.setPadding((int) (4 * dp), 0, (int) (4 * dp), 0);
        tabScroll = new HorizontalScrollView(this);
        tabScroll.setHorizontalScrollBarEnabled(false);
        tabScroll.setBackgroundColor(0xFF161B22);
        tabScroll.addView(tabBar, new LinearLayout.LayoutParams(
            ViewGroup.LayoutParams.WRAP_CONTENT, (int) (38 * dp)));

        // 快捷键行
        LinearLayout keys = new LinearLayout(this);
        keys.setOrientation(LinearLayout.HORIZONTAL);
        keys.setPadding((int) (4 * dp), (int) (4 * dp), (int) (4 * dp), (int) (6 * dp));
        keys.setBackgroundColor(0xFF161B22);
        String[] k = {"ESC", "TAB", "CTRL", "↑", "↓", "←", "→", "|", "~", "HOME", "END"};
        for (final String kk : k) {
            keys.addView(makeKey(kk, (int) (34 * dp)));
            if (kk.equals("CTRL")) ctrlBtn = keyBtn;
        }

        LinearLayout root = new LinearLayout(this);
        root.setOrientation(LinearLayout.VERTICAL);
        root.setBackgroundColor(0xFF0D1117);
        root.addView(tabScroll, new LinearLayout.LayoutParams(
            ViewGroup.LayoutParams.MATCH_PARENT, (int) (38 * dp)));
        root.addView(term, new LinearLayout.LayoutParams(
            ViewGroup.LayoutParams.MATCH_PARENT, 0, 1f));
        android.widget.HorizontalScrollView keyScroll = new android.widget.HorizontalScrollView(this);
        keyScroll.setHorizontalScrollBarEnabled(false);
        keyScroll.addView(keys);
        root.addView(keyScroll, new LinearLayout.LayoutParams(
            ViewGroup.LayoutParams.MATCH_PARENT, ViewGroup.LayoutParams.WRAP_CONTENT));
        setContentView(root);

        // 前台服务保活
        try {
            android.content.Intent si = new android.content.Intent(this, VelaKeepAliveService.class);
            if (android.os.Build.VERSION.SDK_INT >= 26) startForegroundService(si);
            else startService(si);
        } catch (Exception ignored) {}

        newSession();
    }

    /** 解压 assets/rootfs.tar.gz 到 filesDir/rootfs（版本标记，升级重解压） */
    private String bootStat = "";

    private void bootstrap() {
        File files = getFilesDir();
        rootfsDir = new File(files, "rootfs").getAbsolutePath();
        binDir = new File(files, "bin").getAbsolutePath();
        new File(binDir).mkdirs();
        String ver = "v0.9.20";
        File marker = new File(files, ".vela_version");
        boolean need = false;
        try {
            if (!marker.exists() || !ver.equals(new String(readAll(new FileInputStream(marker)), "UTF-8"))) need = true;
        } catch (Exception e) { need = true; }
        // 自愈（Termux 式）：不信任版本标记，每次启动直接验关键文件
        String distro = readDistro();
        File pyChk = new File(rootfsDir, "usr/bin/python3.12");
        if ("vela".equals(distro) && (!pyChk.exists() || pyChk.length() < 1000000)) need = true;
        if (!"vela".equals(distro)) {
            File vshF = new File(rootfsDir, "bin/vsh");
            if (!vshF.exists()) need = true;
        }
        if (need) {
            // 残缺 rootfs（上次解压静默失败）强制重来
            File vshF = new File(rootfsDir, "bin/vsh");
            if (!vshF.exists()) {
                deleteR(new File(rootfsDir));
                marker.delete();
            }
        }
        if (need) {
            try {
                InputStream in = getAssets().open("rootfs.tar.gz");
                java.util.zip.GZIPInputStream gz = new java.util.zip.GZIPInputStream(in, 65536);
                int[] stat = untar(gz, new File(rootfsDir));
                gz.close();
                File vshF = new File(rootfsDir, "bin/vsh");
                if (!vshF.exists()) throw new RuntimeException("解压完成但 rootfs/bin/vsh 不存在（entries=" + stat[0] + " files=" + stat[1] + "）");
                writeAll(marker, ver.getBytes("UTF-8"));
                chmodR(new File(rootfsDir));
                File pyF = new File(rootfsDir, "usr/bin/python3.12");
                File b = new File(binDir, "libvela.so");
                if (b.exists()) b.setExecutable(true, false);
                bootStat = "rootfs 解压 OK entries=" + stat[0] + " files=" + stat[1]
                        + " py=" + (pyF.exists() ? String.valueOf(pyF.length()) : "缺失");
            } catch (Exception e) {
                bootStat = "rootfs 解压失败: " + e;
                marker.delete();
            }
        } else {
            bootStat = "rootfs 复用";
        }
    }

    private static void deleteR(File f) {
        if (f == null || !f.exists()) return;
        File[] ch = f.listFiles();
        if (ch != null) for (File c : ch) deleteR(c);
        f.delete();
    }

    private static byte[] readAll(InputStream in) throws Exception {
        java.io.ByteArrayOutputStream o = new java.io.ByteArrayOutputStream();
        byte[] b = new byte[8192]; int n;
        while ((n = in.read(b)) > 0) o.write(b, 0, n);
        in.close(); return o.toByteArray();
    }
    private static void writeAll(File f, byte[] d) throws Exception {
        FileOutputStream o = new FileOutputStream(f); o.write(d); o.close();
    }

    /** 极简 ustar 解包（普通文件/目录；symlink 忽略——rootfs 自含无链接依赖） */
    private int[] untar(InputStream in, File dest) throws Exception {
        int entries=0, files=0;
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
            if (allZero) { if (++zeroBlocks >= 2) return new int[]{entries, files}; continue; }
            zeroBlocks = 0;
            String name = new String(h, 0, 100).trim();
            if (name.isEmpty()) continue;
            entries++;
            if (h[257] == 'u' && h[258] == 's') { // ustar magic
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
            if (type == '2') { // symlink：真正创建（busybox applet 全靠它）
                String link = new String(h, 157, 100).trim();
                File out = new File(dest, name);
                File p = out.getParentFile();
                if (p != null) p.mkdirs();
                out.delete();
                try { android.system.Os.symlink(link, out.getAbsolutePath()); } catch (Throwable t) { files--; }
                skipPad(in, size);
                skipPad(in, ((size + 511) / 512) * 512 - size);
                continue;
            }
            if (type != '0' && type != '7') { // hardlink/其它：跳过内容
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
                int n = in.read(buf, 0, want);
                if (n < 0) break;
                fo.write(buf, 0, n);
                left -= n;
            }
            fo.close();
            skipPad(in, ((size + 511) / 512) * 512 - size);
        }
    }

    private static void skipPad(InputStream in, long n) throws Exception {
        byte[] d = new byte[4096];
        while (n > 0) {
            int want = (int) Math.min(d.length, n);
            int r = in.read(d, 0, want);
            if (r < 0) break;
            n -= r;
        }
    }

    private void chmodR(File f) {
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

    private void newSession() {
        String ndir = getApplicationInfo().nativeLibraryDir;
        String vsh = rootfsDir + "/bin/vsh";
        // libvela.so 是 musl 静态 ELF：直接 exec，无需 ld.so / 依赖库（Android 动态链接链不可靠）
        String[] cmd = new String[]{ndir + "/libvela.so", vsh};
        String[] env = {
            "VELA_ROOTFS=" + rootfsDir,
            
            "HOME=/home/user",
            "PATH=/sbin:/usr/sbin:/bin:/usr/bin:/usr/local/sbin:/usr/local/bin:/data/pkgs/*/bin",
            "TERM=xterm-256color",
            "SHELL=/bin/vsh",
        };
        // 启动横幅：版本 + libvela 大小 + rootfs 状态（构造前算好，随队列先于进程输出）
        String banner;
        try {
            File lv = new File(ndir, "libvela.so");
            banner = "[VelaTerminal v0.9.20 | libvela " + lv.length() + "B | " + bootStat + "]";
        } catch (Exception e) {
            banner = "[VelaTerminal v0.9.20 | libvela info err: " + e + " | " + bootStat + "]";
        }
        VelSession s = new VelSession(cmd, getFilesDir().getAbsolutePath(), env, null, banner);
        final VelSession fs = s;
        s.setListener(() -> runOnUiThread(() -> {
            fs.drain();
            if (sessions.size() > current && sessions.get(current) == fs) term.invalidate();
        }));
        sessions.add(s);
        current = sessions.size() - 1;
        switchTo(current);
    }


    // ==================== 发行版管理（设置面板） ====================
    private static final String[][] DISTROS = {
        // {id, 显示名, 大小提示, 下载 URL}
        {"vela", "Vela 内置（python3.12 全家桶）", "内置", ""},
        {"alpine", "Alpine Linux 3.24", "4.2MB", "https://gh-proxy.com/https://github.com/Quor-a/vela-distros/releases/download/v1/alpine.tar.gz"},
        {"ubuntu", "Ubuntu 24.04 LTS", "30MB", "https://gh-proxy.com/https://github.com/Quor-a/vela-distros/releases/download/v1/ubuntu.tar.gz"},
        {"debian", "Debian 13 (trixie)", "116MB", "https://gh-proxy.com/https://github.com/Quor-a/vela-distros/releases/download/v1/debian.tar.gz"},
    };

    private String readDistro() {
        try {
            File f = new File(getFilesDir(), ".vela_distro");
            if (!f.exists()) return "vela";
            String s = new String(readAll(new FileInputStream(f)), "UTF-8").trim();
            return s.isEmpty() ? "vela" : s;
        } catch (Exception e) { return "vela"; }
    }

    private void writeDistro(String id) throws Exception {
        writeAll(new File(getFilesDir(), ".vela_distro"), id.getBytes("UTF-8"));
    }

    /** ⚙ 设置面板：发行版列表 + 当前高亮 + 点击切换/下载 */
    private void showSettings() {
        String cur = readDistro();
        CharSequence[] names = new CharSequence[DISTROS.length];
        for (int i = 0; i < DISTROS.length; i++) {
            String mark = DISTROS[i][0].equals(cur) ? "  ● 当前" : "";
            names[i] = DISTROS[i][1] + "（" + DISTROS[i][2] + "）" + mark;
        }
        new AlertDialog.Builder(this)
            .setTitle("发行版设置")
            .setItems(names, (d, which) -> {
                String id = DISTROS[which][0];
                if (id.equals(cur)) return;
                confirmSwitch(id);
            })
            .setNegativeButton("取消", null)
            .show();
    }

    private void confirmSwitch(String id) {
        String name = id;
        for (String[] d : DISTROS) if (d[0].equals(id)) name = d[1];
        new AlertDialog.Builder(this)
            .setTitle("切换到 " + name + "？")
            .setMessage("当前 rootfs 会被删除重建，所有终端会话关闭。")
            .setPositiveButton("切换", (d, w) -> doSwitch(id))
            .setNegativeButton("取消", null)
            .show();
    }

    private void doSwitch(String id) {
        final android.app.AlertDialog dlg = new AlertDialog.Builder(this)
            .setTitle("切换中").setMessage("准备…").setCancelable(false).show();
        final android.os.Handler h = new android.os.Handler(getMainLooper());
        new Thread(() -> {
            try {
                String cached = new File(getFilesDir(), "distros/" + id + ".tar.gz").getAbsolutePath();
                if (!id.equals("vela")) {
                    File cf = new File(cached);
                    if (!cf.exists() || cf.length() < 100000) {
                        String url = "";
                        for (String[] d : DISTROS) if (d[0].equals(id)) url = d[3];
                        final String furl = url;
                        h.post(() -> dlg.setMessage("下载中 0KB…"));
                        new File(cf.getParent()).mkdirs();
                        java.net.HttpURLConnection c =
                            (java.net.HttpURLConnection) new java.net.URL(furl).openConnection();
                        c.setConnectTimeout(30000); c.setReadTimeout(60000);
                        c.connect();
                        if (c.getResponseCode() != 200) throw new RuntimeException("HTTP " + c.getResponseCode());
                        long total = c.getContentLength();
                        InputStream in = new java.io.BufferedInputStream(c.getInputStream(), 65536);
                        FileOutputStream fo = new FileOutputStream(cf);
                        final long[] gotPtr = {0};
                        byte[] b = new byte[65536]; int n; long lastPct = -1;
                        while ((n = in.read(b)) > 0) {
                            fo.write(b, 0, n); gotPtr[0] += n;
                            final long pct = total > 0 ? gotPtr[0] * 100 / total : gotPtr[0] / 100000;
                            if (pct != lastPct) { lastPct = pct;
                                h.post(() -> dlg.setMessage(total > 0
                                    ? "下载中 " + pct + "%（" + gotPtr[0] / 1000000 + "MB）"
                                    : "下载中 " + gotPtr[0] / 1000000 + "MB…")); }
                        }
                        fo.close(); in.close(); c.disconnect();
                        if (cf.length() < 100000) throw new RuntimeException("下载不完整 " + cf.length());
                        final File cfc = cf;
                    }
                }
                final String stat = rebuildRootfs(id, id.equals("vela") ? null : cached);
                writeDistro(id);
                h.post(() -> dlg.setMessage("切换完成：" + stat));
                // 换 rootfs 必须重启全部会话（旧进程还拿着旧内存映射）
                h.postDelayed(() -> {
                    dlg.dismiss();
                    runOnUiThread(() -> {
                        for (VelSession s2 : new ArrayList<>(sessions)) s2.destroy();
                        sessions.clear(); current = -1; refreshTabs();
                        newSession();
                    });
                }, 800);
            } catch (Exception e) {
                String msg = "切换失败: " + e;
                h.post(() -> { dlg.setMessage(msg); dlg.setCancelable(true); });
            }
        }, "distro-switch").start();
    }

    /** 删除当前 rootfs 并从 tar.gz 重建；src=null 时用 assets 内置包 */
    private String rebuildRootfs(String id, String src) throws Exception {
        File files = getFilesDir();
        deleteR(new File(rootfsDir));
        new File(files, ".vela_version").delete();
        InputStream in;
        if (src == null) in = getAssets().open("rootfs.tar.gz");
        else in = new FileInputStream(src);
        java.util.zip.GZIPInputStream gz = new java.util.zip.GZIPInputStream(in, 65536);
        int[] stat = untar(gz, new File(rootfsDir));
        gz.close();
        File vshF = new File(rootfsDir, "bin/vsh");
        if (!vshF.exists()) throw new RuntimeException("解压完成但 bin/vsh 不存在 entries=" + stat[0]);
        chmodR(new File(rootfsDir));
        File b = new File(binDir, "libvela.so");
        if (b.exists()) b.setExecutable(true, false);
        bootStat = "rootfs[" + id + "] 解压 OK entries=" + stat[0] + " files=" + stat[1];
        return bootStat;
    }

    private void switchTo(int idx) {
        if (idx < 0 || idx >= sessions.size()) return;
        current = idx;
        VelSession s = sessions.get(idx);
        s.drain();
        term.attach(s.screen, s.parser, null, s::write);
        refreshTabs();
    }

    /** 扁平胶囊按键（去系统 Button 立体默认样式） */
    private android.widget.TextView keyBtn;

    private android.widget.TextView makeKey(String label, int h) {
        android.widget.TextView b = new android.widget.TextView(this);
        b.setText(label);
        b.setTextSize(12);
        b.setSingleLine(true);
        b.setTextColor(0xFFC9D1D9);
        b.setGravity(Gravity.CENTER);
        b.setPadding((int) (10 * getResources().getDisplayMetrics().density), 0,
                     (int) (10 * getResources().getDisplayMetrics().density), 0);
        android.graphics.drawable.GradientDrawable bg =
            new android.graphics.drawable.GradientDrawable();
        bg.setColor(0xFF21262D);
        bg.setCornerRadius(6 * getResources().getDisplayMetrics().density);
        b.setBackground(bg);
        float dp = getResources().getDisplayMetrics().density;
        LinearLayout.LayoutParams lp = new LinearLayout.LayoutParams((int) (52 * dp), h);
        lp.setMargins((int) (2 * dp), 0, (int) (2 * dp), 0);
        b.setLayoutParams(lp);
        b.setOnClickListener(v -> handleKey(label, b));
        keyBtn = b;
        return b;
    }

    /** 标签胶囊：当前项高亮指示条 */
    private android.widget.TextView makeTab(String label, boolean active, View.OnClickListener oc) {
        android.widget.TextView b = new android.widget.TextView(this);
        b.setText(label);
        b.setTextSize(12);
        b.setTypeface(b.getTypeface(), active ? android.graphics.Typeface.BOLD : android.graphics.Typeface.NORMAL);
        b.setTextColor(active ? 0xFF58A6FF : 0xFF8B949E);
        b.setGravity(Gravity.CENTER);
        b.setPadding((int) (12 * getResources().getDisplayMetrics().density), 0,
                     (int) (12 * getResources().getDisplayMetrics().density), 0);
        android.graphics.drawable.GradientDrawable bg =
            new android.graphics.drawable.GradientDrawable();
        bg.setColor(active ? 0xFF21262D : 0x00000000);
        bg.setCornerRadius(6 * getResources().getDisplayMetrics().density);
        b.setBackground(bg);
        LinearLayout.LayoutParams lp = new LinearLayout.LayoutParams(
            ViewGroup.LayoutParams.WRAP_CONTENT, ViewGroup.LayoutParams.MATCH_PARENT);
        lp.setMargins((int) (2 * getResources().getDisplayMetrics().density), (int) (3 * getResources().getDisplayMetrics().density),
                      (int) (2 * getResources().getDisplayMetrics().density), (int) (3 * getResources().getDisplayMetrics().density));
        b.setLayoutParams(lp);
        b.setOnClickListener(oc);
        return b;
    }

    private void refreshTabs() {
        tabBar.removeAllViews();
        tabBar.addView(makeTab("＋", false, v -> newSession()));
        tabBar.addView(makeTab("⚙", false, v -> showSettings()));
        for (int i = 0; i < sessions.size(); i++) {
            final int idx = i;
            tabBar.addView(makeTab(String.valueOf(i + 1), i == current, v -> switchTo(idx)));
        }
        tabScroll.post(() -> tabScroll.fullScroll(HorizontalScrollView.FOCUS_RIGHT));
    }

    private void handleKey(String k, android.widget.TextView btn) {
        if (sessions.isEmpty() || current < 0) return;
        VelSession session = sessions.get(current);
        switch (k) {
            case "ESC": session.write("\u001b"); break;
            case "TAB": session.write("\t"); break;
            case "CTRL":
                ctrlOn = !ctrlOn;
                if (term.editor != null) term.editor.ctrlNext = ctrlOn;
                btn.setTextColor(ctrlOn ? 0xFF3FB950 : 0xFFC9D1D9);
                return;
            case "↑": session.write("\u001b[A"); break;
            case "↓": session.write("\u001b[B"); break;
            case "←": session.write("\u001b[D"); break;
            case "→": session.write("\u001b[C"); break;
            case "HOME": session.write("\u001b[H"); break;
            case "END": session.write("\u001b[F"); break;
            case "|": session.write("|"); break;
            case "~": session.write("~"); break;
        }
        term.invalidate();
    }

    @Override
    public boolean onKeyDown(int keyCode, KeyEvent event) {
        if (term.onKeyDown(keyCode, event)) return true;
        return super.onKeyDown(keyCode, event);
    }

    private void closeSession(int idx) {
        if (idx < 0 || idx >= sessions.size()) return;
        VelSession s = sessions.get(idx);
        sessions.remove(idx);
        s.destroy();
        if (sessions.isEmpty()) { finish(); return; }
        switchTo(Math.min(current, sessions.size() - 1));
    }
}
