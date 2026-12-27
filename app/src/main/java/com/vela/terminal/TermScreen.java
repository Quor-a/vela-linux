package com.vela.terminal;

/**
 * VelTerm 屏幕缓冲（自研）。
 * 属性 long：[fg 24bit][bg 24bit][flags 8bit]
 * flags: 1 bold, 2 underline, 4 reverse, 8 italic, 16 dim
 * 主屏：lineList 概念 —— 用固定数组 + 有效计数，历史行自然累积。
 * 备用屏：固定 rows，无历史。
 */
public class TermScreen {
    public static int DEFAULT_FG = 0xC9D1D9, DEFAULT_BG = 0x0D1117;
    public static boolean lightTheme = false;
    public static final int[] PALETTE = {
        0x000000, 0xcd3131, 0x0dbc79, 0xe5e510, 0x2472c8, 0xbc3fbc, 0x11a8cd, 0xe5e5e5,
        0x666666, 0xf14c4c, 0x23d18b, 0xf5f543, 0x3b8eea, 0xd670d6, 0x29b8db, 0xffffff
    };

    public static class Cell {
        public char ch = ' ';
        public long attr = pack(DEFAULT_FG, DEFAULT_BG, 0);
    }

    public static final int MAX_HISTORY = 500;
    private static final int CAP = MAX_HISTORY + 300;

    public int rows, cols;
    /** 主屏行（有效行数 = historyLines + rows） */
    public Cell[][] lines = new Cell[CAP][];
    public int lineCount = 0;
    public int historyLines = 0;
    public int curRow, curCol;
    public int viewOffset = 0;
    public int scrollTop = 0, scrollBot;
    public long curAttr = pack(DEFAULT_FG, DEFAULT_BG, 0);
    public boolean cursorVisible = true, autowrap = true;
    public int pendingWrap = 0;
    public int savedRow, savedCol;
    public long savedAttr = pack(DEFAULT_FG, DEFAULT_BG, 0);
    // 备用屏
    public Cell[][] altLines;
    public int altCurRow, altCurCol;
    public int altScrollTop, altScrollBot;
    public long altAttr = pack(DEFAULT_FG, DEFAULT_BG, 0);
    public boolean useAlt = false;
    public String title = "";

    public TermScreen(int cols, int rows) {
        this.cols = cols; this.rows = rows;
        scrollBot = rows - 1;
        for (int i = 0; i < rows; i++) lines[lineCount++] = blankRow(cols);
        altLines = new Cell[rows][];
        for (int i = 0; i < rows; i++) altLines[i] = blankRow(cols);
        altScrollBot = rows - 1;
    }

    public static long pack(int fg, int bg, int flags) {
        return (((long) fg & 0xFFFFFFL) << 32) | (((long) bg & 0xFFFFFFL) << 8) | flags;
    }
    public static int fg(long a) { return (int) ((a >>> 32) & 0xFFFFFFL); }
    public static int bg(long a) { return (int) ((a >>> 8) & 0xFFFFFFL); }
    public static int flags(long a) { return (int) (a & 0xFFL); }

    public Cell[][] active() { return useAlt ? altLines : lines; }

    /** 可见区行 */
    public Cell[] visibleLine(int vrow) {
        if (useAlt) return altLines[vrow];
        int idx = historyLines - viewOffset + vrow;
        if (idx < 0 || idx >= lineCount) return blankRow(cols);
        return lines[idx];
    }
    public int historyCount() { return useAlt ? 0 : historyLines; }

    public int curRowActive() { return useAlt ? altCurRow : curRow; }
    public void setCurRowActive(int r) { if (useAlt) altCurRow = r; else curRow = r; }
    public int curColActive() { return useAlt ? altCurCol : curCol; }
    public void setCurColActive(int c) { if (useAlt) altCurCol = c; else curCol = c; }
    public int scrollTopA() { return useAlt ? altScrollTop : scrollTop; }
    public int scrollBotA() { return useAlt ? altScrollBot : scrollBot; }
    public long curAttrA() { return useAlt ? altAttr : curAttr; }
    public void setCurAttrA(long a) { if (useAlt) altAttr = a; else curAttr = a; }

    public Cell[] blankRow(int ncols) {
        Cell[] r = new Cell[ncols];
        for (int c = 0; c < ncols; c++) r[c] = new Cell();
        return r;
    }

    public void resize(int ncols, int nrows) {
        // 主屏：保留可见区内容，历史丢弃（简单可靠）
        Cell[][] nl = new Cell[CAP][];
        int keep = Math.min(lineCount, nrows);
        int start = lineCount - keep;
        for (int i = 0; i < keep; i++) {
            Cell[] src = lines[start + i];
            Cell[] row = new Cell[ncols];
            for (int c = 0; c < ncols; c++) {
                row[c] = new Cell();
                if (src != null && c < src.length) { row[c].ch = src[c].ch; row[c].attr = src[c].attr; }
            }
            nl[i] = row;
        }
        lines = nl;
        lineCount = keep;
        while (lineCount < nrows) lines[lineCount++] = blankRow(ncols);
        historyLines = 0; viewOffset = 0;
        curRow = Math.min(curRow, nrows - 1); curCol = Math.min(curCol, ncols - 1);
        pendingWrap = 0;
        scrollTop = 0; scrollBot = nrows - 1;
        // 备用屏重建
        altLines = new Cell[nrows][];
        for (int i = 0; i < nrows; i++) altLines[i] = blankRow(ncols);
        altScrollTop = 0; altScrollBot = nrows - 1;
        altCurRow = Math.min(altCurRow, nrows - 1); altCurCol = Math.min(altCurCol, ncols - 1);
        this.cols = ncols; this.rows = nrows;
    }

    /** 光标处换行（滚动区域内） */
    public void newline() {
        int r = curRowActive();
        if (r == scrollBotA()) scrollUp();
        else if (r < rows - 1) setCurRowActive(r + 1);
    }

    public void scrollUp() {
        int top = scrollTopA(), bot = scrollBotA();
        if (useAlt) {
            Cell[] gone = altLines[top];
            for (int i = top; i < bot; i++) altLines[i] = altLines[i + 1];
            altLines[bot] = gone; clearRow(gone);
        } else if (top == 0 && bot == rows - 1) {
            // 全屏滚动：底部行成为历史
            if (lineCount < CAP) {
                lines[lineCount++] = blankRow(cols);
            } else {
                // 容量满：丢最老历史一行
                int drop = historyLines > 0 ? 1 : 0;
                if (drop > 0) {
                    System.arraycopy(lines, 1, lines, 0, lineCount - 1);
                    lineCount--;
                    lines[lineCount++] = blankRow(cols);
                } else {
                    Cell[] gone = lines[top];
                    for (int i = top; i < bot; i++) lines[i] = lines[i + 1];
                    lines[bot] = gone; clearRow(gone);
                    return;
                }
            }
            historyLines++;
        } else {
            Cell[] gone = lines[histBase() + top];
            for (int i = top; i < bot; i++) lines[histBase() + i] = lines[histBase() + i + 1];
            lines[histBase() + bot] = gone; clearRow(gone);
        }
        viewOffset = 0;
    }

    public int histBase() { return useAlt ? 0 : historyLines; }

    public void scrollDown() {
        int top = scrollTopA(), bot = scrollBotA();
        Cell[][] a = active();
        Cell[] gone = a[histBase() + bot];
        for (int i = bot; i > top; i--) a[histBase() + i] = a[histBase() + i - 1];
        a[histBase() + top] = gone; clearRow(gone);
    }

    public void clearRow(Cell[] row) {
        long a = curAttrA();
        for (int c = 0; c < row.length; c++) { row[c].ch = ' '; row[c].attr = a; }
    }

    public void saveCursor() {
        savedRow = curRowActive(); savedCol = curColActive();
        savedAttr = curAttrA();
    }
    public void restoreCursor() {
        setCurRowActive(Math.min(savedRow, rows - 1)); setCurColActive(Math.min(savedCol, cols - 1));
        setCurAttrA(savedAttr);
        pendingWrap = 0;
    }

    public void switchAlt(boolean alt) {
        if (alt == useAlt) return;
        if (alt) saveCursor();
        useAlt = alt;
        viewOffset = 0;
        pendingWrap = 0;
        if (!alt) restoreCursor();
    }

    /** CJK 等宽字符判断（East Asian Wide 简表） */
    public static boolean isWide(int cp) {
        return (cp >= 0x1100 && cp <= 0x115F) || cp == 0x2329 || cp == 0x232A
            || (cp >= 0x2E80 && cp <= 0x303E) || (cp >= 0x3041 && cp <= 0x33FF)
            || (cp >= 0x3400 && cp <= 0x4DBF) || (cp >= 0x4E00 && cp <= 0x9FFF)
            || (cp >= 0xA000 && cp <= 0xA4CF) || (cp >= 0xAC00 && cp <= 0xD7A3)
            || (cp >= 0xF900 && cp <= 0xFAFF) || (cp >= 0xFE30 && cp <= 0xFE4F)
            || (cp >= 0xFF00 && cp <= 0xFF60) || (cp >= 0xFFE0 && cp <= 0xFFE6)
            || (cp >= 0x20000 && cp <= 0x3FFFD);
    }

    /** 写入码点（宽字符占两格） */
    public void putCodePoint(int cp) {
        if (cp < 0x10000) { putChar((char) cp); return; }
        if (!Character.isValidCodePoint(cp)) return;
        // 补充平面字符取代理字符
        putChar(Character.toChars(cp)[0]);
    }

    /** 光标写入字符（含回绕） */
    public void putChar(char ch) {
        Cell[][] a = active();
        if (pendingWrap == 1 && autowrap) {
            pendingWrap = 0;
            setCurColActive(0);
            newline();
        }
        int r = curRowActive(), c = curColActive();
        boolean wide = isWide(ch);
        if (wide && c + 1 >= cols) { // 行尾放不下宽字符：回绕
            setCurColActive(0); newline();
            r = curRowActive(); c = 0;
        }
        int idx = useAlt ? r : histBase() + r;
        if (idx < 0) idx = 0;
        // 历史缓冲增长需受 CAP 约束：满时滚动丢最旧行，防止 lines[lineCount++] 越界崩溃
        while (!useAlt && histBase() + curRowActive() >= lineCount) {
            if (lineCount < CAP) {
                lines[lineCount++] = blankRow(cols);
            } else {
                // 满：从头部丢一行（historyLines 减小 → histBase 变小，收敛不死循环）
                System.arraycopy(lines, 1, lines, 0, lineCount - 1);
                lineCount--;
                lines[lineCount++] = blankRow(cols);
                if (historyLines > 0) historyLines--;
            }
        }
        idx = useAlt ? r : histBase() + r;
        if (idx >= lineCount) idx = lineCount - 1;
        if (idx >= a.length) { // 兜底：行号越界不崩，钳到最后一行（alt 屏异常场景）
            idx = a.length - 1;
            setCurRowActive(idx);
        }
        int cc = Math.min(Math.max(c, 0), cols - 1);
        a[idx][cc] = writeCell(a[idx][cc], ch);
        if (wide) {
            Cell tail = (cc + 1 < cols) ? a[idx][cc + 1] : null;
            if (tail != null) { tail.ch = 0; tail.attr = curAttrA() | 0x20L; }
        }
        if (cc + 1 >= cols) { pendingWrap = 1; setCurColActive(cols - 1); }
        else setCurColActive(cc + 1 + (wide ? 1 : 0));
    }
    private Cell writeCell(Cell cell, char ch) {
        cell.ch = ch; cell.attr = curAttrA();
        return cell;
    }

    public void shiftLeft(int row, int startCol, int count) {
        Cell[] l = active()[histBase() + row];
        for (int c = startCol; c < cols; c++) {
            if (c + count < cols) l[c] = l[c + count];
            else { l[c] = new Cell(); l[c].attr = curAttrA(); }
        }
    }
    public void shiftRight(int row, int startCol, int count) {
        Cell[] l = active()[histBase() + row];
        for (int c = cols - 1; c >= startCol + count; c--) l[c] = l[c - count];
        for (int c = startCol; c < Math.min(startCol + count, cols); c++) { l[c] = new Cell(); l[c].attr = curAttrA(); }
    }

    public void scrollHistory(int delta) {
        if (useAlt) return;
        viewOffset = Math.max(0, Math.min(historyLines, viewOffset + delta));
    }
}
