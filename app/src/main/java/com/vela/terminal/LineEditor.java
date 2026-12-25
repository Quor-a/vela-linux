package com.vela.terminal;

import java.util.ArrayList;

/**
 * 本地行编辑器：vela 内核无 tty 回显，输入在终端侧回显。
 * 字符进缓冲并画到屏幕；Enter 整行发送 + "\n"；Backspace 本地删；↑↓ 翻历史；Ctrl 修饰下一键。
 */
public class LineEditor {
    private final TermScreen screen;
    private final Send send;
    public interface Send { void send(String s); }

    private final StringBuilder buf = new StringBuilder();
    private final ArrayList<String> history = new ArrayList<>();
    private int histIdx = -1; // -1 = 当前缓冲
    public boolean ctrlNext = false;
    public boolean altNext = false;

    public LineEditor(TermScreen screen, Send send) {
        this.screen = screen;
        this.send = send;
    }

    public void typeText(String s) {
        for (int i = 0; i < s.length(); ) {
            int cp = s.codePointAt(i);
            i += Character.charCount(cp);
            if (cp == '\n' || cp == '\r') { commit(); continue; }
            if (ctrlNext && cp < 0x80) {
                char c = Character.toUpperCase((char) cp);
                if (c >= '@' && c <= '_') { send.send(String.valueOf((char) (c - '@'))); ctrlNext = false; continue; }
                ctrlNext = false;
            }
            if (cp == 0x7F || cp == '\b') { backspace(); continue; }
            if (cp < 0x20) { send.send(String.valueOf((char) cp)); continue; } // 控制字符直发
            echo(cp);
        }
    }

    private void echo(int cp) {
        buf.appendCodePoint(cp);
        send.send(new String(Character.toChars(cp))); // vsh 端回显，顺序永远正确
    }

    private void backspace() {
        if (buf.length() == 0) return;
        int last = buf.codePointBefore(buf.length());
        buf.setLength(buf.length() - Character.charCount(last));
        send.send("\u007f"); // vsh 端擦除
    }

    public void commit() {
        String line = buf.toString();
        buf.setLength(0);
        if (line.length() > 0) {
            history.add(line);
            if (history.size() > 200) history.remove(0);
        }
        histIdx = -1;
        send.send("\n"); // vsh 已逐字符回显过内容，只需换行
    }

    /** ↑/↓ 翻历史：重画当前行 */
    public void historyMove(int dir) {
        if (history.isEmpty()) return;
        int ni = histIdx + dir;
        if (ni < -1) ni = -1;
        if (ni >= history.size()) ni = history.size() - 1;
        if (ni == histIdx) return;
        histIdx = ni;
        // 擦除当前输入行（逐字符发退格，vsh 端回显擦除），再发新行内容
        for (int i = 0; i < buf.length(); i++) send.send("\u007f");
        buf.setLength(0);
        String s2 = histIdx >= 0 ? history.get(histIdx) : "";
        for (int i = 0; i < s2.length(); ) {
            int cp = s2.codePointAt(i);
            i += Character.charCount(cp);
            buf.appendCodePoint(cp);
            send.send(new String(Character.toChars(cp)));
        }
    }

    /** Ctrl+C：清缓冲 */
    public void cancelLine() {
        buf.setLength(0);
        histIdx = -1;
        ctrlNext = false;
    }
}
