package com.vela.terminal;

import android.app.Activity;
import android.graphics.Color;
import android.os.Bundle;
import android.view.Gravity;
import android.view.KeyEvent;
import android.view.View;
import android.view.ViewGroup;
import android.widget.Button;
import android.widget.EditText;
import android.widget.LinearLayout;

public class MainActivity extends Activity {
    private VelTermView term;
    private VelSession session;

    @Override
    protected void onCreate(Bundle savedInstanceState) {
        super.onCreate(savedInstanceState);
        term = new VelTermView(this);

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
        root.addView(term, new LinearLayout.LayoutParams(
            ViewGroup.LayoutParams.MATCH_PARENT, 0, 1f));
        root.addView(keys, new LinearLayout.LayoutParams(
            ViewGroup.LayoutParams.MATCH_PARENT, ViewGroup.LayoutParams.WRAP_CONTENT));
        setContentView(root);

        String ndir = getApplicationInfo().nativeLibraryDir;
        String[] cmd = {ndir + "/libvela.so", "gsh"};
        session = new VelSession(cmd, getFilesDir().getAbsolutePath(), null, () ->
            runOnUiThread(() -> { session.drain(); term.invalidate(); }));
        term.attach(session.screen, session.parser, null, s -> session.write(s));
    }

    private Button ctrlBtn;
    private boolean ctrlOn = false;
    private void handleKey(String k, Button btn) {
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
}
