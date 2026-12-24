package com.vela.terminal;

import android.content.Context;
import android.graphics.Canvas;
import android.graphics.Paint;
import android.graphics.Typeface;
import android.util.AttributeSet;
import android.view.KeyEvent;
import android.view.MotionEvent;
import android.view.GestureDetector;
import android.app.AlertDialog;
import android.view.View;
import android.view.inputmethod.BaseInputConnection;
import android.view.inputmethod.EditorInfo;
import android.view.inputmethod.InputConnection;
import java.io.OutputStream;

/**
 * VelTerm 终端视图：等宽渲染 + 滚动 + 键盘/软键输入。
 */
public class VelTermView extends View implements GestureDetector.OnGestureListener {
    private TermScreen screen;
    private AnsiParser parser;
    private OutputStream pty;
    private Paint textPaint, bgPaint, cursorPaint;
    private float fontSize = 30f;
    private float charW, lineH;
    private GestureDetector gesture;
    public interface KeySink { void send(String s); }
    private KeySink keySink;
    public LineEditor editor;

    public VelTermView(Context c) { this(c, null); }
    public VelTermView(Context c, AttributeSet a) {
        super(c, a);
        textPaint = new Paint(Paint.ANTI_ALIAS_FLAG);
        textPaint.setTypeface(Typeface.MONOSPACE);
        textPaint.setTextSize(fontSize);
        bgPaint = new Paint();
        cursorPaint = new Paint();
        measureFont();
        gesture = new GestureDetector(c, this);
    }

    @Override public void onShowPress(MotionEvent e) {}

    {
        setFocusable(true); setFocusableInTouchMode(true);
    }

    private void measureFont() {
        textPaint.setTextSize(fontSize);
        charW = textPaint.measureText("M");
        if (charW <= 0) charW = fontSize * 0.6f;
        Paint.FontMetrics fm = textPaint.getFontMetrics();
        lineH = fm.descent - fm.ascent;
    }

    public void attach(TermScreen screen, AnsiParser parser, OutputStream pty, KeySink sink) {
        this.screen = screen; this.parser = parser; this.pty = pty; this.keySink = sink;
        editor = new LineEditor(screen, sink::send);
        computeGrid();
        invalidate();
    }

    public int getCols() { return Math.max(20, (int) (getWidth() / charW)); }
    public int getRows() { return Math.max(6, (int) (getHeight() / lineH)); }

    private void computeGrid() {
        if (screen != null && getWidth() > 0 && getHeight() > 0) {
            int c = getCols(), r = getRows();
            if (c != screen.cols || r != screen.rows) screen.resize(c, r);
        }
    }

    @Override protected void onSizeChanged(int w, int h, int ow, int oh) {
        super.onSizeChanged(w, h, ow, oh);
        computeGrid();
    }

    public void toggleTheme() {
        TermScreen.lightTheme = !TermScreen.lightTheme;
        if (TermScreen.lightTheme) {
            TermScreen.DEFAULT_FG = 0x1B1B1B; TermScreen.DEFAULT_BG = 0xFAFAFA;
        } else {
            TermScreen.DEFAULT_FG = 0xE6E6E6; TermScreen.DEFAULT_BG = 0x101010;
        }
        TermScreen.Cell def = new TermScreen.Cell();
        for (int r = 0; r < screen.rows; r++) {
            TermScreen.Cell[] l = screen.visibleLine(r);
            for (int c = 0; c < screen.cols; c++) {
                if (l[c].ch == ' ') l[c].attr = TermScreen.pack(TermScreen.DEFAULT_FG, TermScreen.DEFAULT_BG, 0);
            }
        }
        screen.curAttr = TermScreen.pack(TermScreen.DEFAULT_FG, TermScreen.DEFAULT_BG, 0);
        screen.altAttr = screen.curAttr;
        invalidate();
    }

    public void clearScreen() {
        if (!screen.useAlt) { screen.historyLines = 0; screen.viewOffset = 0; }
        for (int r = 0; r < screen.rows; r++) screen.clearRow(screen.visibleLine(r));
        screen.setCurRowActive(0); screen.setCurColActive(0);
        invalidate();
    }

    public void adjustFontSize(float delta) {
        fontSize = Math.max(10f, Math.min(60f, fontSize + delta));
        measureFont();
        computeGrid();
        invalidate();
    }

    public float getFontLineSpacing() { return lineH; }
    public float getFontWidth() { return charW; }

    @Override protected void onDraw(Canvas cv) {
        if (screen == null) return;
        cv.drawColor(TermScreen.pack(TermScreen.DEFAULT_BG, 0, 0) & 0xFFFFFFFF);
        int rows = screen.rows, cols = screen.cols;
        int hist = screen.historyCount();
        int vo = Math.min(screen.viewOffset, hist);
        for (int vr = 0; vr < rows; vr++) {
            int lineIdx = hist - vo + vr;
            TermScreen.Cell[] line = screen.visibleLine(vr);
            int y = (int) (vr * lineH - textPaint.getFontMetrics().ascent);
            // 按属性分段画（减少 paint 切换）
            int c = 0;
            while (c < cols) {
                // 跳过宽字符尾格
                if (line[c].ch == 0 && (TermScreen.flags(line[c].attr) & 0x20) != 0) { c++; continue; }
                long a = line[c].attr & ~0x20L;
                int start = c;
                while (c < cols) {
                    if (line[c].ch == 0 && (TermScreen.flags(line[c].attr) & 0x20) != 0) break; // 尾格
                    if ((line[c].attr & ~0x20L) != a) break;
                    if (c > start && TermScreen.isWide(line[c].ch)) break;
                    if (c > start && TermScreen.isWide(line[c - 1].ch)) break;
                    c++;
                }
                boolean reverse = (TermScreen.flags(a) & 4) != 0;
                int fgc = reverse ? TermScreen.bg(a) : TermScreen.fg(a);
                int bgc = reverse ? TermScreen.fg(a) : TermScreen.bg(a);
                if ((bgc & 0xFF000000) == 0) bgc |= 0xFF000000;
                if ((fgc & 0xFF000000) == 0) fgc |= 0xFF000000;
                if (bgc != (0xFF000000 | TermScreen.DEFAULT_BG)) {
                    bgPaint.setColor(bgc);
                    cv.drawRect(start * charW, vr * lineH, c * charW, (vr + 1) * lineH, bgPaint);
                }
                textPaint.setColor(fgc);
                textPaint.setFakeBoldText((TermScreen.flags(a) & 1) != 0);
                // 含宽字符的段逐格画（CJK 字宽≠网格宽，整串画会漂移）；纯 ASCII 整串画
                boolean hasWide = false;
                for (int k = start; k < c; k++) if (TermScreen.isWide(line[k].ch)) { hasWide = true; break; }
                if (hasWide) {
                    for (int k = start; k < c; k++) {
                        if (line[k].ch == 0) continue;
                        cv.drawText(String.valueOf(line[k].ch), k * charW, y, textPaint);
                    }
                } else {
                    StringBuilder sb = new StringBuilder();
                    for (int k = start; k < c; k++) sb.append(line[k].ch == 0 ? ' ' : line[k].ch);
                    cv.drawText(sb.toString(), start * charW, y, textPaint);
                }
                if ((TermScreen.flags(a) & 2) != 0) {
                    cv.drawRect(start * charW, vr * lineH + lineH - 2, c * charW, vr * lineH + lineH - 1, textPaint);
                }
            }
        }
        // 光标（视口底部时）
        if (screen.cursorVisible && vo == 0 && !screen.useAlt) {
            int cr = screen.curRow, cc = screen.curCol;
            if (cr >= 0 && cr < rows) {
                cursorPaint.setColor(TermScreen.lightTheme ? 0x40000000 : 0x40FFFFFF);
                cv.drawRect(cc * charW, cr * lineH, (cc + 1) * charW, (cr + 1) * lineH, cursorPaint);
            }
        }
    }

    /* ---------- 输入 ---------- */
    public void sendKeys(String s) {
        if (editor != null) editor.typeText(s);
        else if (keySink != null) keySink.send(s);
        invalidate();
    }

    @Override public boolean onKeyDown(int keyCode, KeyEvent event) {
        if (screen == null) return super.onKeyDown(keyCode, event);
        boolean ctrl = event.isCtrlPressed();
        boolean alt = event.isAltPressed();
        boolean shift = event.isShiftPressed();
        int uni = event.getUnicodeChar();
        String s = keyFor(keyCode, ctrl, alt, shift, event);
        if (s != null) { sendKeys(s); return true; }
        if (ctrl && uni >= 0x61 && uni <= 0x7A) { // Ctrl+a..z
            sendKeys(new String(Character.toChars(uni - 0x61 + 1)));
            return true;
        }
        if (ctrl && uni >= 0x40 && uni <= 0x5F) {
            sendKeys(new String(Character.toChars(uni - 0x40 + 1)));
            return true;
        }
        if (alt && uni > 0 && uni < 0x7F) {
            sendKeys("\u001b" + new String(Character.toChars(uni)));
            return true;
        }
        return super.onKeyDown(keyCode, event);
    }

    public void setEditor(KeySink sink) { editor = new LineEditor(screen, sink::send); }

    private String keyFor(int kc, boolean ctrl, boolean alt, boolean shift, KeyEvent ev) {
        switch (kc) {
            case KeyEvent.KEYCODE_ENTER: return "\r";
            case KeyEvent.KEYCODE_DEL: return "\u007f";
            case KeyEvent.KEYCODE_TAB: return "\t";
            case KeyEvent.KEYCODE_ESCAPE: return "\u001b";
            case KeyEvent.KEYCODE_DPAD_UP:
                if (shift) return scroll(1);
                if (editor != null && !ctrl) { editor.historyMove(-1); invalidate(); return ""; }
                return seq("A", ctrl ? 1 : 0);
            case KeyEvent.KEYCODE_DPAD_DOWN:
                if (shift) return scroll(-1);
                if (editor != null && !ctrl) { editor.historyMove(1); invalidate(); return ""; }
                return seq("B", ctrl ? 1 : 0);
            case KeyEvent.KEYCODE_DPAD_RIGHT: return seq("C", ctrl ? 5 : 0);
            case KeyEvent.KEYCODE_DPAD_LEFT: return seq("D", ctrl ? 5 : 0);
            case KeyEvent.KEYCODE_MOVE_HOME: case KeyEvent.KEYCODE_HOME: return "\u001b[H";
            case KeyEvent.KEYCODE_MOVE_END: return "\u001b[F";
            case KeyEvent.KEYCODE_PAGE_UP: return scroll(screen.rows - 1);
            case KeyEvent.KEYCODE_PAGE_DOWN: return scroll(-(screen.rows - 1));
            case KeyEvent.KEYCODE_CTRL_LEFT: case KeyEvent.KEYCODE_CTRL_RIGHT: return "";
            default: return null;
        }
    }
    private String scroll(int d) { screen.scrollHistory(d); invalidate(); return ""; }
    private String seq(String suffix, int mod) {
        if (mod == 1) return "\u001b[1;5" + suffix;
        if (mod == 5) return "\u001b[1;3" + suffix;
        return "\u001b[" + suffix;
    }

    /* ---------- 手势：触摸滚动 + 点击唤出软键盘 ---------- */
    @Override public boolean onTouchEvent(MotionEvent e) {
        boolean r = gesture.onTouchEvent(e);
        if (e.getAction() == MotionEvent.ACTION_UP) {
            performClick();
        }
        return true;
    }
    @Override public boolean onDown(MotionEvent e) { return true; }
    @Override public boolean onFling(MotionEvent e1, MotionEvent e2, float vx, float vy) {
        int lines = (int) (-vy / 800f * screen.rows / 3f);
        if (lines != 0) { screen.scrollHistory(lines); invalidate(); }
        return true;
    }
    @Override public boolean onScroll(MotionEvent e1, MotionEvent e2, float dx, float dy) {
        screen.scrollHistory((int) (dy / lineH));
        invalidate();
        return true;
    }
    @Override public boolean onSingleTapUp(MotionEvent e) {
        if (screen != null && !screen.useAlt) openUrlAt((int) (e.getX() / charW), (int) (e.getY() / lineH));
        requestFocus();
        android.view.inputmethod.InputMethodManager imm = (android.view.inputmethod.InputMethodManager)
            getContext().getSystemService(Context.INPUT_METHOD_SERVICE);
        if (imm != null) imm.showSoftInput(this, 0);
        return true;
    }
    private void openUrlAt(int col, int row) {
        if (row < 0 || row >= screen.rows) return;
        TermScreen.Cell[] l = screen.visibleLine(row);
        if (col >= l.length) return;
        // 向两侧扩展找 URL（http:// 或 https:// 开头）
        int start = col, end = col;
        while (start > 0 && l[start - 1].ch != ' ' && l[start - 1].ch != 0) start--;
        while (end < l.length - 1 && l[end + 1].ch != ' ' && l[end + 1].ch != 0) end++;
        StringBuilder sb = new StringBuilder();
        for (int c = start; c <= end; c++) sb.append(l[c].ch == 0 ? ' ' : l[c].ch);
        String tok = sb.toString();
        int hi = tok.indexOf("http://"), si = tok.indexOf("https://");
        int ui = hi >= 0 ? hi : si;
        if (ui < 0) return;
        String url = tok.substring(ui);
        int sp = url.indexOf(' ');
        if (sp > 0) url = url.substring(0, sp);
        final String u = url;
        new AlertDialog.Builder(getContext()).setTitle("打开链接").setMessage(u)
            .setPositiveButton("打开", (d, w) -> {
                try {
                    getContext().startActivity(new android.content.Intent(android.content.Intent.ACTION_VIEW,
                        android.net.Uri.parse(u)));
                } catch (Exception ignored) {}
            }).setNegativeButton("取消", null).show();
    }

    @Override public void onLongPress(MotionEvent e) {
        android.widget.PopupMenu pm = new android.widget.PopupMenu(getContext(), this);
        pm.getMenu().add("复制屏幕文本");
        pm.getMenu().add("粘贴");
        pm.setOnMenuItemClickListener(mi -> {
            String t = String.valueOf(mi.getTitle());
            if (t.equals("复制屏幕文本")) {
                StringBuilder sb = new StringBuilder();
                for (int r = 0; r < screen.rows; r++) {
                    TermScreen.Cell[] l = screen.visibleLine(r);
                    for (int c = 0; c < screen.cols; c++) sb.append(l[c].ch == 0 ? ' ' : l[c].ch);
                    sb.append('\n');
                }
                android.content.ClipboardManager cm = (android.content.ClipboardManager)
                    getContext().getSystemService(Context.CLIPBOARD_SERVICE);
                cm.setPrimaryClip(android.content.ClipData.newPlainText("term", sb.toString()));
                android.widget.Toast.makeText(getContext(), "已复制", 0).show();
            } else if (t.equals("粘贴")) {
                android.content.ClipboardManager cm = (android.content.ClipboardManager)
                    getContext().getSystemService(Context.CLIPBOARD_SERVICE);
                if (cm.hasPrimaryClip() && cm.getPrimaryClip() != null) {
                    CharSequence cs = cm.getPrimaryClip().getItemAt(0).coerceToText(getContext());
                    if (cs != null) sendKeys(cs.toString());
                }
            }
            return true;
        });
        pm.show();
    }
    @Override public boolean performClick() { return super.performClick(); }

    @Override public InputConnection onCreateInputConnection(EditorInfo outAttrs) {
        outAttrs.inputType = EditorInfo.TYPE_NULL;
        outAttrs.imeOptions = EditorInfo.IME_FLAG_NO_FULLSCREEN | EditorInfo.IME_ACTION_NONE;
        return new TermInputConnection(this, false);
    }
}
