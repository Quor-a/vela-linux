package com.vela.terminal;

/**
 * VelTerm ANSI/VT100/xterm 解析器（自研）。
 * 支持：C0、CSI（CUU/CUD/CUF/CUB/CUP/CHA/ED/EL/SU/SD/SGR/DECSTBM/DA/DSR/ICH/DCH/ECH/DECSET-RESET）、
 * OSC（标题）、DECSC/DECRC、备屏 1049、256/truecolor SGR、autowrap、滚动区域、UTF-8。
 */
public class AnsiParser {
    private static final int S_GROUND = 0, S_ESC = 1, S_CSI = 2, S_OSC = 3, S_OSC_ESC = 4, S_CHARSET = 5;

    private final TermScreen screen;
    private int state = S_GROUND;
    private final StringBuilder params = new StringBuilder();
    private char privateMark = 0; // '?' '>' 等
    private int utfRemain = 0, utfAcc = 0;
    public boolean newlineMode = false;
    public interface Bell { void onBell(); }
    public interface Title { void onTitle(String t); }
    private Bell bell; private Title titleCb;
    public interface Reply { void onReply(String s); }
    private Reply replyCb;
    public void setReply(Reply r) { replyCb = r; }

    public AnsiParser(TermScreen screen, Bell b, Title t) {
        this.screen = screen; this.bell = b; this.titleCb = t;
    }

    public void feed(byte[] data, int len) {
        for (int i = 0; i < len; i++) {
            int b = data[i] & 0xFF;
            if (utfRemain > 0) {
                utfAcc = (utfAcc << 6) | (b & 0x3F);
                if (--utfRemain == 0) {
                    codePoint(utfAcc);
                    utfAcc = 0;
                }
                continue;
            }
            if (b < 0x80) { byte_(b); }
            else if ((b & 0xE0) == 0xC0) { utfAcc = b & 0x1F; utfRemain = 1; }
            else if ((b & 0xF0) == 0xE0) { utfAcc = b & 0x0F; utfRemain = 2; }
            else if ((b & 0xF8) == 0xF0) { utfAcc = b & 0x07; utfRemain = 3; }
            else byte_(b);
        }
    }

    private void codePoint(int cp) {
        if (state == S_GROUND && Character.isValidCodePoint(cp) && cp >= 0x20)
            screen.putCodePoint(cp);
    }

    private void byte_(int b) {
        switch (state) {
            case S_GROUND: ground(b); break;
            case S_ESC:
                state = S_GROUND;
                esc(b);
                break;
            case S_CSI: csi(b); break;
            case S_OSC:
                if (b == 7) { oscEnd(); } // BEL 结束
                else if (b == 0x1B) { state = S_OSC_ESC; }
                else params.append((char) b);
                break;
            case S_OSC_ESC:
                if (b == '\\') { oscEnd(); state = S_GROUND; }
                else { state = S_OSC; params.append((char) 0x1B).append((char) b); }
                break;
            case S_CHARSET: state = S_GROUND; break;
        }
    }

    private void ground(int b) {
        switch (b) {
            case 0x1B: state = S_ESC; params.setLength(0); privateMark = 0; break;
            case '\n': case 0x0B: case 0x0C:
                pendingWrapClear();
                if (newlineMode) screen.setCurColActive(0);
                screen.newline();
                break;
            case '\r': pendingWrapClear(); screen.setCurColActive(0); break;
            case '\t': {
                int c = screen.curColActive();
                int n = Math.min(((c / 8) + 1) * 8, screen.cols - 1);
                screen.setCurColActive(n);
                break;
            }
            case '\b': pendingWrapClear(); screen.setCurColActive(Math.max(0, screen.curColActive() - 1)); break;
            case 7: if (bell != null) bell.onBell(); break;
            default:
                if (b >= 0x20) screen.putChar((char) b);
        }
    }
    private void pendingWrapClear() { screen.pendingWrap = 0; }

    private void esc(int b) {
        switch (b) {
            case '[': state = S_CSI; params.setLength(0); privateMark = 0; break;
            case ']': state = S_OSC; params.setLength(0); break;
            case '7': screen.saveCursor(); break;            // DECSC
            case '8': screen.restoreCursor(); break;          // DECRC
            case 'D': screen.newline(); break;                // IND
            case 'M': reverseIndex(); break;                  // RI
            case 'E': screen.setCurColActive(0); screen.newline(); break; // NEL
            case 'c': reset(); break;                         // RIS
            case '(': case ')': case '#': state = S_CHARSET; break;
            case '=': case '>': break;                        // keypad modes ignore
            default: break;
        }
    }

    private void reset() {
        screen.switchAlt(false);
        screen.scrollTop = 0; screen.scrollBot = screen.rows - 1;
        screen.setCurRowActive(0); screen.setCurColActive(0);
        screen.curAttr = TermScreen.pack(TermScreen.DEFAULT_FG, TermScreen.DEFAULT_BG, 0);
        screen.cursorVisible = true; screen.autowrap = true;
        screen.historyLines = 0; screen.viewOffset = 0;
    }

    private void reverseIndex() {
        int r = screen.curRowActive();
        if (r == screen.scrollTopA()) screen.scrollDown();
        else screen.setCurRowActive(Math.max(0, r - 1));
    }

    private void csi(int b) {
        if (b >= '0' && b <= '9' || b == ';' || b == ':') { params.append((char) b); return; }
        if (b == '?' || b == '>' || b == '=' || b == '<') { privateMark = (char) b; return; }
        if (b == 0x1B) { state = S_ESC; params.setLength(0); privateMark = 0; return; }
        if (b < 0x40 || b > 0x7E) return; // 中间字节忽略
        state = S_GROUND;
        int[] p = parseParams();
        char cmd = (char) b;
        TermScreen s = screen;
        switch (cmd) {
            case 'A': cuu(p.length > 0 ? p[0] : 1); break;
            case 'B': case 'e': cuu(-(p.length > 0 ? p[0] : 1)); break;
            case 'C': {
                int c = Math.min(s.cols - 1, s.curColActive() + (p.length > 0 ? p[0] : 1));
                s.pendingWrap = 0; s.setCurColActive(c); break;
            }
            case 'D': {
                int c = Math.max(0, s.curColActive() - (p.length > 0 ? p[0] : 1));
                s.pendingWrap = 0; s.setCurColActive(c); break;
            }
            case 'E': cuu(-(p.length > 0 ? p[0] : 1)); s.setCurColActive(0); break;
            case 'F': cuu(p.length > 0 ? p[0] : 1); s.setCurColActive(0); break;
            case 'G': case '`': {
                int c = Math.min(s.cols - 1, Math.max(0, (p.length > 0 ? p[0] : 1) - 1));
                s.pendingWrap = 0; s.setCurColActive(c); break;
            }
            case 'H': case 'f': {
                int r = Math.min(s.rows - 1, Math.max(0, (p.length > 0 ? p[0] : 1) - 1));
                int c = Math.min(s.cols - 1, Math.max(0, (p.length > 1 ? p[1] : 1) - 1));
                s.pendingWrap = 0; s.setCurRowActive(r); s.setCurColActive(c); break;
            }
            case 'J': eraseDisplay(p.length > 0 ? p[0] : 0); break;
            case 'K': eraseLine(p.length > 0 ? p[0] : 0); break;
            case 'L': { // IL
                int r = s.curRowActive(); int n = p.length > 0 ? Math.max(1, p[0]) : 1;
                for (int i = 0; i < n; i++) s.scrollDown();
                s.setCurRowActive(r); s.setCurColActive(0); break;
            }
            case 'M': { // DL
                int n = p.length > 0 ? Math.max(1, p[0]) : 1;
                for (int i = 0; i < n; i++) s.scrollUp();
                s.setCurColActive(0); break;
            }
            case 'P': { // DCH
                int r = s.curRowActive();
                s.shiftLeft(r, s.curColActive(), p.length > 0 ? Math.max(1, p[0]) : 1);
                break;
            }
            case '@': { // ICH
                int r = s.curRowActive();
                s.shiftRight(r, s.curColActive(), p.length > 0 ? Math.max(1, p[0]) : 1);
                break;
            }
            case 'X': { // ECH
                int r = s.curRowActive(); int n = p.length > 0 ? Math.max(1, p[0]) : 1;
                for (int c = s.curColActive(); c < Math.min(s.cols, s.curColActive() + n); c++) {
                    s.active()[s.histBase() + r][c].ch = ' '; s.active()[s.histBase() + r][c].attr = s.curAttrA();
                }
                break;
            }
            case 'S': { int n = p.length > 0 ? Math.max(1, p[0]) : 1; for (int i = 0; i < n; i++) s.scrollUp(); break; }
            case 'T': { int n = p.length > 0 ? Math.max(1, p[0]) : 1; for (int i = 0; i < n; i++) s.scrollDown(); break; }
            case 'm': sgr(p); break;
            case 'r': { // DECSTBM
                int top = p.length > 0 ? Math.max(1, p[0]) - 1 : 0;
                int bot = p.length > 1 ? Math.min(s.rows, p[1]) - 1 : s.rows - 1;
                if (top < bot) {
                    if (s.useAlt) { s.altScrollTop = top; s.altScrollBot = bot; }
                    else { s.scrollTop = top; s.scrollBot = bot; }
                    s.setCurRowActive(0); s.setCurColActive(0);
                }
                break;
            }
            case 's': s.saveCursor(); break;
            case 'u': s.restoreCursor(); break;
            case 'h': modes(p, true); break;
            case 'l': modes(p, false); break;
            case 'c': // DA (VT102): ESC[?6c
                if (replyCb != null) replyCb.onReply("\u001b[?6c");
                break;
            case 'n': // DSR
                if (replyCb != null) {
                    int what = p.length > 0 ? p[0] : 0;
                    if (what == 5) replyCb.onReply("\u001b[0n");
                    else if (what == 6) replyCb.onReply("\u001b[" + (s.curRowActive() + 1) + ";" + (s.curColActive() + 1) + "R");
                }
                break;
            case 'd': { // VPA
                int r = Math.min(s.rows - 1, Math.max(0, (p.length > 0 ? p[0] : 1) - 1));
                s.pendingWrap = 0; s.setCurRowActive(r); break;
            }
            default: break;
        }
    }

    private void cuu(int n) {
        TermScreen s = screen;
        int r = s.curRowActive() - n;
        if (r < s.scrollTopA()) r = s.scrollTopA();
        if (r > s.scrollBotA()) r = s.scrollBotA();
        s.pendingWrap = 0; s.setCurRowActive(r);
    }

    private int[] parseParams() {
        if (params.length() == 0) return new int[0];
        String[] parts = params.toString().split("[;:]");
        int[] out = new int[parts.length];
        for (int i = 0; i < parts.length; i++) {
            try { out[i] = Integer.parseInt(parts[i]); } catch (Exception e) { out[i] = 0; }
        }
        return out;
    }

    private void eraseDisplay(int mode) {
        TermScreen s = screen;
        TermScreen.Cell[][] a = s.active();
        int hb = s.histBase();
        int cr = s.curRowActive(), cc = s.curColActive();
        for (int r = 0; r < s.rows; r++) {
            boolean from = mode == 0 ? r > cr || (r == cr) : mode == 1 ? r < cr || (r == cr) : true;
            if (mode == 0) {
                if (r < cr) continue;
                if (r == cr) { for (int c = cc; c < s.cols; c++) { a[hb + r][c].ch = ' '; a[hb + r][c].attr = s.curAttrA(); } continue; }
                for (int c = 0; c < s.cols; c++) { a[hb + r][c].ch = ' '; a[hb + r][c].attr = s.curAttrA(); }
            } else if (mode == 1) {
                if (r > cr) continue;
                if (r == cr) { for (int c = 0; c <= cc; c++) { a[hb + r][c].ch = ' '; a[hb + r][c].attr = s.curAttrA(); } continue; }
                for (int c = 0; c < s.cols; c++) { a[hb + r][c].ch = ' '; a[hb + r][c].attr = s.curAttrA(); }
            } else {
                for (int c = 0; c < s.cols; c++) { a[hb + r][c].ch = ' '; a[hb + r][c].attr = s.curAttrA(); }
            }
        }
        if (mode == 2 || mode == 3) { if (!s.useAlt) { s.historyLines = 0; s.viewOffset = 0; } }
    }

    private void eraseLine(int mode) {
        TermScreen s = screen;
        TermScreen.Cell[] l = s.active()[s.histBase() + s.curRowActive()];
        int cc = s.curColActive();
        if (mode == 0) for (int c = cc; c < s.cols; c++) { l[c].ch = ' '; l[c].attr = s.curAttrA(); }
        else if (mode == 1) for (int c = 0; c <= cc; c++) { l[c].ch = ' '; l[c].attr = s.curAttrA(); }
        else for (int c = 0; c < s.cols; c++) { l[c].ch = ' '; l[c].attr = s.curAttrA(); }
    }

    private void modes(int[] p, boolean set) {
        TermScreen s = screen;
        for (int m : p) {
            if (privateMark != '?') continue;
            switch (m) {
                case 25: s.cursorVisible = set; break;
                case 7: s.autowrap = set; if (!set) s.pendingWrap = 0; break;
                case 1049: case 47: case 1047:
                    s.switchAlt(set);
                    if (set && m == 1049) { // 进备屏清屏
                        TermScreen.Cell[][] a = s.active();
                        for (int r = 0; r < s.rows; r++) s.clearRow(a[r]);
                        s.setCurRowActive(0); s.setCurColActive(0);
                    }
                    break;
                default: break;
            }
        }
    }

    private void sgr(int[] p) {
        TermScreen s = screen;
        if (p.length == 0) p = new int[]{0};
        long attr = s.curAttrA();
        int fg = TermScreen.fg(attr), bg = TermScreen.bg(attr);
        int flags = TermScreen.flags(attr);
        for (int i = 0; i < p.length; i++) {
            int v = p[i];
            switch (v) {
                case 0: fg = TermScreen.DEFAULT_FG; bg = TermScreen.DEFAULT_BG; flags = 0; break;
                case 1: flags |= 1; break;
                case 2: flags |= 16; break;
                case 3: flags |= 8; break;
                case 4: flags |= 2; break;
                case 7: flags |= 4; break;
                case 22: flags &= ~(1 | 16); break;
                case 23: flags &= ~8; break;
                case 24: flags &= ~2; break;
                case 27: flags &= ~4; break;
                case 39: fg = TermScreen.DEFAULT_FG; break;
                case 49: bg = TermScreen.DEFAULT_BG; break;
                case 38: case 48: {
                    int[] c = new int[1];
                    int val = colorParam(p, i, c);
                    i = c[0];
                    if (v == 38) fg = val; else bg = val;
                    break;
                }
                default:
                    if (v >= 30 && v <= 37) fg = TermScreen.PALETTE[v - 30];
                    else if (v >= 90 && v <= 97) fg = TermScreen.PALETTE[v - 90 + 8];
                    else if (v >= 40 && v <= 47) bg = TermScreen.PALETTE[v - 40];
                    else if (v >= 100 && v <= 107) bg = TermScreen.PALETTE[v - 100 + 8];
                    break;
            }
        }
        long na = TermScreen.pack(fg, bg, flags);
        s.setCurAttrA(na);
    }

    /** 38;5;n 或 38;2;r;g;b，返回颜色值并推进索引 */
    private int colorParam(int[] p, int i, int[] nextIdx) {
        if (i + 1 < p.length && p[i + 1] == 5) {
            nextIdx[0] = i + 2;
            int n = i + 2 < p.length ? p[i + 2] : 0;
            nextIdx[0] = i + 2;
            return palette256(n);
        } else if (i + 1 < p.length && p[i + 1] == 2) {
            int r = i + 2 < p.length ? p[i + 2] : 0;
            int g = i + 3 < p.length ? p[i + 3] : 0;
            int b = i + 4 < p.length ? p[i + 4] : 0;
            nextIdx[0] = i + 4;
            return 0xFF000000 | (clamp(r) << 16) | (clamp(g) << 8) | clamp(b);
        }
        nextIdx[0] = i;
        return TermScreen.DEFAULT_FG;
    }

    private static int clamp(int v) { return Math.max(0, Math.min(255, v)); }
    private static int cv(int v) { return v == 0 ? 0 : 55 + v * 40; }

    public static int palette256(int n) {
        if (n < 16) return TermScreen.PALETTE[n & 15];
        if (n < 232) {
            n -= 16;
            int r = n / 36, g = (n % 36) / 6, b = n % 6;
            return 0xFF000000 | (cv(r) << 16) | (cv(g) << 8) | cv(b);
        }
        n -= 232;
        int v = 8 + n * 10;
        return 0xFF000000 | (v << 16) | (v << 8) | v;
    }

    private void oscEnd() {
        String o = params.toString();
        if (o.startsWith("0;") || o.startsWith("2;")) {
            String t = o.substring(2);
            int xi = t.indexOf(";"); // 2;xtitle
            screen.title = t;
            if (titleCb != null) titleCb.onTitle(t);
        }
        params.setLength(0);
    }
}
