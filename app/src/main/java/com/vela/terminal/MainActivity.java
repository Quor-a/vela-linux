package com.vela.terminal;

import android.app.Activity;
import android.app.AlertDialog;
import android.graphics.Color;
import android.os.Bundle;
import android.view.Gravity;
import android.view.KeyEvent;
import android.view.View;
import android.view.ViewGroup;
import android.widget.Button;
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
    private Button ctrlBtn;
    private boolean ctrlOn = false;
    private String rootfsDir;
    private String binDir;

    @Override
    protected void onCreate(Bundle savedInstanceState) {
        super.onCreate(savedInstanceState);
        term = new VelTermView(this);

        // 首次启动：解压 rootfs
        bootstrap();

        // 顶部标签栏
        tabBar = new LinearLayout(this);
        tabBar.setOrientation(LinearLayout.HORIZONTAL);
        tabScroll = new HorizontalScrollView(this);
        tabScroll.setHorizontalScrollBarEnabled(false);
        tabScroll.addView(tabBar, new LinearLayout.LayoutParams(
            ViewGroup.LayoutParams.WRAP_CONTENT, (int) (40 * getResources().getDisplayMetrics().density)));

        // 快捷键行
        LinearLayout keys = new LinearLayout(this);
        keys.setOrientation(LinearLayout.HORIZONTAL);
        String[] k = {"ESC", "TAB", "CTRL", "UP", "DOWN", "LEFT", "RIGHT", "|", "-", "HOME", "END"};
        for (final String kk : k) {
            Button b = new Button(this);
            b.setText(kk);
            b.setAllCaps(false);
            b.setTextSize(10);
            b.setPadding(4, 0, 4, 0);
            LinearLayout.LayoutParams lp = new LinearLayout.LayoutParams(
                ViewGroup.LayoutParams.WRAP_CONTENT, ViewGroup.LayoutParams.WRAP_CONTENT, 1f);
            b.setLayoutParams(lp);
            b.setOnClickListener(v -> handleKey(kk, b));
            keys.addView(b);
            if (kk.equals("CTRL")) ctrlBtn = b;
        }

        LinearLayout root = new LinearLayout(this);
        root.setOrientation(LinearLayout.VERTICAL);
        root.setBackgroundColor(Color.parseColor("#101010"));
        root.addView(tabScroll, new LinearLayout.LayoutParams(
            ViewGroup.LayoutParams.MATCH_PARENT, (int) (44 * getResources().getDisplayMetrics().density)));
        root.addView(term, new LinearLayout.LayoutParams(
            ViewGroup.LayoutParams.MATCH_PARENT, 0, 1f));
        root.addView(keys, new LinearLayout.LayoutParams(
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
    private void bootstrap() {
        File files = getFilesDir();
        rootfsDir = new File(files, "rootfs").getAbsolutePath();
        binDir = new File(files, "bin").getAbsolutePath();
        new File(binDir).mkdirs();
        String ver = "v0.9.0";
        File marker = new File(files, ".vela_version");
        boolean need = false;
        try {
            if (!marker.exists() || !ver.equals(new String(readAll(new FileInputStream(marker)), "UTF-8"))) need = true;
        } catch (Exception e) { need = true; }
        if (need) {
            try {
                InputStream in = getAssets().open("rootfs.tar.gz");
                java.util.zip.GZIPInputStream gz = new java.util.zip.GZIPInputStream(in, 65536);
                untar(gz, files);
                gz.close();
                writeAll(marker, ver.getBytes("UTF-8"));
                chmodR(new File(rootfsDir));
                File b = new File(binDir, "libvela.so");
                if (b.exists()) b.setExecutable(true, false);
            } catch (Exception e) {
                new AlertDialog.Builder(this)
                    .setTitle("初始化失败")
                    .setMessage(String.valueOf(e))
                    .setPositiveButton("确定", null).show();
            }
        }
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
    private void untar(InputStream in, File dest) throws Exception {
        byte[] h = new byte[512];
        int zeroBlocks = 0;
        while (true) {
            int off = 0;
            while (off < 512) {
                int n = in.read(h, off, 512 - off);
                if (n < 0) return;
                off += n;
            }
            boolean allZero = true;
            for (byte x : h) if (x != 0) { allZero = false; break; }
            if (allZero) { if (++zeroBlocks >= 2) return; continue; }
            zeroBlocks = 0;
            String name = new String(h, 0, 100).trim();
            if (name.isEmpty()) continue;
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
            if (type != '0' && type != '7') { // symlink/hardlink/其它：跳过内容
                File p = new File(dest, name).getParentFile();
                if (p != null) p.mkdirs();
                skipPad(in, size);
                continue;
            }
            File out = new File(dest, name);
            File parent = out.getParentFile();
            if (parent != null) parent.mkdirs();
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
        while (n > 0) { long r = in.skip(n); if (r <= 0) break; n -= r; }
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
            || n.equals("vpkg") || n.equals("distro") || n.endsWith(".so")) {
            f.setExecutable(true, false);
        }
    }

    private void newSession() {
        String ndir = getApplicationInfo().nativeLibraryDir;
        String vsh = rootfsDir + "/bin/vsh";
        String[] cmd = {ndir + "/libvela.so", vsh};
        String[] env = {
            "VELA_ROOTFS=" + rootfsDir,
            "HOME=/home/user",
            "PATH=/bin:/usr/bin:/usr/sbin:/data/pkgs/*/bin",
            "TERM=xterm-256color",
            "SHELL=/bin/vsh",
        };
        VelSession s = new VelSession(cmd, getFilesDir().getAbsolutePath(), env, null);
        final VelSession fs = s;
        s.setListener(() -> runOnUiThread(() -> {
            fs.drain();
            if (sessions.size() > current && sessions.get(current) == fs) term.invalidate();
        }));
        sessions.add(s);
        current = sessions.size() - 1;
        switchTo(current);
    }

    private void switchTo(int idx) {
        if (idx < 0 || idx >= sessions.size()) return;
        current = idx;
        VelSession s = sessions.get(idx);
        s.drain();
        term.attach(s.screen, s.parser, null, s::write);
        refreshTabs();
    }

    private void refreshTabs() {
        tabBar.removeAllViews();
        Button addTab = new Button(this);
        addTab.setText("+");
        addTab.setTextSize(12);
        addTab.setOnClickListener(v -> newSession());
        tabBar.addView(addTab, new LinearLayout.LayoutParams(
            ViewGroup.LayoutParams.WRAP_CONTENT, ViewGroup.LayoutParams.MATCH_PARENT));
        for (int i = 0; i < sessions.size(); i++) {
            final int idx = i;
            Button b = new Button(this);
            b.setText(i == current ? "[" + (i + 1) + "]" : String.valueOf(i + 1));
            b.setTextSize(12);
            b.setPadding(8, 0, 8, 0);
            b.setOnClickListener(v -> switchTo(idx));
            tabBar.addView(b, new LinearLayout.LayoutParams(
                ViewGroup.LayoutParams.WRAP_CONTENT, ViewGroup.LayoutParams.MATCH_PARENT));
        }
        tabScroll.post(() -> tabScroll.fullScroll(HorizontalScrollView.FOCUS_RIGHT));
    }

    private void handleKey(String k, Button btn) {
        if (sessions.isEmpty() || current < 0) return;
        VelSession session = sessions.get(current);
        switch (k) {
            case "ESC": session.write("\u001b"); break;
            case "TAB": session.write("\t"); break;
            case "CTRL":
                ctrlOn = !ctrlOn;
                if (term.editor != null) term.editor.ctrlNext = ctrlOn;
                btn.setText(ctrlOn ? "CTRL*" : "CTRL");
                return;
            case "UP": session.write("\u001b[A"); break;
            case "DOWN": session.write("\u001b[B"); break;
            case "LEFT": session.write("\u001b[D"); break;
            case "RIGHT": session.write("\u001b[C"); break;
            case "HOME": session.write("\u001b[H"); break;
            case "END": session.write("\u001b[F"); break;
            case "|": session.write("|"); break;
            case "-": session.write("-"); break;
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
