// velavt_impl.c — VelaTerminal 的最小 VT 实现（退化方案）。
// 按 hosts/android/src/vt.c 的 appine_vt_* ABI 与帧编码约定实现，替代 libghostty-vt：
//   - UTF-8 + ESC/CSI/SGR/OSC 状态机（光标/滚动/滚动区/备用屏/DEC 模式）
//   - 滚动回看（环形行缓冲）、选区、搜索、快照（自洽格式）、提示符标记（OSC 133）
//   - 效果上报：铃/剪贴板(OSC 52)/标题(OSC 0,2)/进度(OSC 9;4)/提示符标记
//   - 不支持：Kitty 图片协议（image 一律失败）、Kitty 键盘协议（用 legacy 编码）
// 线程约定沿用 velavt_jni.c：所有调用在 tab 的 term 锁内。

#include <stdbool.h>
#include <stddef.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

// ---- 帧格式常量（vt.c 注释约定）----
#define FRAME_HEADER_BYTES 64
#define ROW_HEADER_BYTES 12
#define CELL_BYTES 16
#define ATTR_BOLD (1u << 0)
#define ATTR_ITALIC (1u << 1)
#define ATTR_FAINT (1u << 2)
#define ATTR_BLINK (1u << 3)
#define ATTR_INVERSE (1u << 4)
#define ATTR_INVISIBLE (1u << 5)
#define ATTR_STRIKE (1u << 6)
#define ATTR_OVERLINE (1u << 7)
#define ATTR_UNDERLINE_MASK (7u << 8)
#define ATTR_WIDTH_MASK (3u << 12)
#define WIDTH_NARROW 0u
#define WIDTH_WIDE 1u
#define WIDTH_TAIL 2u
#define WIDTH_HEAD 3u
#define ATTR_MATCH (1u << 14)
#define ATTR_SELECTED_MATCH (1u << 15)
#define FLAG_MOUSE 0x01
#define FLAG_ALT 0x02
#define FLAG_ALT_SCROLL 0x04
#define FLAG_ROWS_SKIPPED 0x08
#define FLAG_SELECTION 0x10
#define FLAG_SELECTION_RECT 0x20
#define FLAG_SEARCH_PENDING 0x40
#define FLAG_UNSETTLED 0x80

// effects 常量（velavt_jni.c）
#define APPINE_CLIPBOARD_NONE 0
#define APPINE_CLIPBOARD_TEXT 1
#define APPINE_CLIPBOARD_CLEAR 2
#define APPINE_PROMPT_NONE 0
#define APPINE_PROMPT_FULL 1
#define APPINE_PROMPT_ASH 2
#define APPINE_COMPRESS_DONE 0
#define APPINE_COMPRESS_STEP 1
#define APPINE_COMPRESS_WAIT 2
#define STATUS_HEADER_BYTES 7

#define MAX_GRAPHEME 4
#define SB_MAX 1200

typedef struct {
  uint32_t cp[MAX_GRAPHEME]; // cp[0]=0 表示空格
  uint8_t n;                 // codepoint 数，0 = 空格
  uint32_t fg, bg;           // 0xAARRGGBB 或 0（默认）
  uint16_t attrs;            // 帧属性位（不含 MATCH/SELECTED_MATCH）
  uint16_t link;             // 超链接 id（0 无），存到链接表
} Cell;

typedef struct {
  Cell *cells; // cols 个
  uint8_t wrap;   // 上行自动换行挂起
  uint8_t mark;   // 语义提示符标记：0 无，1 prompt 起点(OSC 133;A)，2 输出结束(133;D)
} SbRow;       // 滚动回看行（绝对历史）

typedef struct {
  Cell *cells;
  uint8_t wrap;
  uint8_t mark;
} Row;         // 活动屏行（同构，方便统一处理）

typedef struct {
  uint32_t bells;
  int32_t clipboard; // APPINE_CLIPBOARD_*
  uint8_t *clip; size_t clip_len;
  bool notified; uint8_t *title; size_t title_len; uint8_t *body; size_t body_len;
  int32_t progress_state, progress;
  uint8_t *statuses; size_t statuses_len;
  uint32_t clipboard_reads; uint8_t clipboard_read_kind;
  bool clipboard_reset; uint64_t clipboard_generation;
  bool command_finished, command_has_exit; int32_t command_exit; uint64_t command_ms;
  bool tmux_detached;
} Effects;

typedef struct {
  uint32_t start_row, start_col; // 绝对行号（scroll 坐标：0=最旧历史行）
  uint32_t end_row, end_col;
  bool rect;
} Selection;

typedef struct {
  uint8_t *needle; size_t needle_len;
  bool active;
  uint32_t *rows; size_t rows_len, rows_cap; // 命中的绝对行号，旧→新
  int64_t selected; // rows 里的下标
} Search;

struct AppineVt {
  uint16_t cols, rows;
  uint32_t cw, ch;
  // 颜色
  uint32_t fg_default, bg_default, cursor_color; // 0xAARRGGBB
  bool light;
  uint32_t palette[256];
  // 屏
  Row *screen;      // rows
  SbRow *sb;        // 环形
  size_t sb_cap, sb_len, sb_head; // sb_head=最旧行下标
  // 光标
  uint32_t cx, cy;
  uint32_t cur_fg, cur_bg; uint16_t cur_attrs;
  bool cursor_visible;
  uint8_t cursor_style_app; // app 请求：0 bar 1 block 2 underline
  bool cursor_blink_app;
  int32_t cursor_style_override; // set_cursor：-1 无
  bool cursor_blink_override;
  bool password_input;
  // 保存的光标（DECSC / alt 屏切换）
  struct { uint32_t x, y; uint32_t fg, bg; uint16_t attrs; } saved;
  // 模式
  bool alt; bool alt_scroll; bool app_cursor; bool mouse_any, mouse_press, mouse_motion, mouse_sgr;
  bool bracket_paste, focus_events, sync_output;
  uint16_t scroll_top, scroll_bot; // 滚动区（0 基，含）
  // 视口：0=最旧（最上），sb_len=贴底
  uint32_t viewport; // 相对 scroll 区第一行：viewport = scroll_offset
  // 解析状态
  int state; // 0 ground 1 esc 2 csi 3 osc 4 utf8 5 dcs-ish(ignore)
  uint8_t utf[4]; int utf_n, utf_need;
  char csi_buf[64]; int csi_n; char csi_priv; bool csi_query; char csi_inter;
  char osc_buf[4096]; int osc_n;
  uint32_t osc_esc; // OSC 里 0x1b\\ 结束标记
  // 回复
  uint8_t *replies; size_t replies_len, replies_cap;
  bool replies_valid;
  // 效果
  Effects ef;
  uint8_t *title; size_t title_len; bool title_changed;
  // 选区/搜索
  Selection sel; bool has_sel;
  Search sr;
  // 超链接
  char **links; size_t links_len, links_cap; uint16_t cur_link;
  // 快照记账
  uint64_t snap_seq, snap_committed;
  bool snap_pending;
};

typedef struct AppineVt AppineVt;

typedef struct {
  AppineVt *vt;       // frame_begin 时冻结
  bool full;
  bool have_last;
  uint16_t cols, rows;
  Cell *last;         // rows*cols：上次发出的可见行
  uint8_t *row_dirty;
  uint8_t *marks;     // rows*2 视口搜索标记（未直接用，保留）
  uint8_t *buf; size_t len, cap;
} AppineVtRender;

#define ATTR_NAME AppineVtEffects
typedef struct {
  uint32_t bells;
  int32_t clipboard;
  const uint8_t *clip;
  size_t clip_len;
  bool notified;
  const uint8_t *title;
  size_t title_len;
  const uint8_t *body;
  size_t body_len;
  int32_t progress_state;
  int32_t progress;
  const uint8_t *statuses;
  size_t statuses_len;
  uint32_t clipboard_reads;
  uint8_t clipboard_read_kind;
  bool clipboard_reset;
  uint64_t clipboard_generation;
  bool command_finished;
  bool command_has_exit;
  int32_t command_exit;
  uint64_t command_ms;
  bool tmux_detached;
} AppineVtEffects;

// ---- 小工具 ----

static void *xrealloc(void *p, size_t n) { void *q = realloc(p, n ? n : 1); return q; }

static void buf_put(uint8_t **b, size_t *len, size_t *cap, const void *d, size_t n) {
  if (*len + n > *cap) {
    size_t c = *cap ? *cap : 256;
    while (c < *len + n) c *= 2;
    uint8_t *nb = xrealloc(*b, c);
    if (!nb) return;
    *b = nb; *cap = c;
  }
  memcpy(*b + *len, d, n);
  *len += n;
}
static void reply_push(AppineVt *vt, const void *d, size_t n) {
  buf_put(&vt->replies, &vt->replies_len, &vt->replies_cap, d, n);
  vt->replies_valid = true;
}
static void le16(uint8_t *p, uint16_t v) { p[0] = v & 0xff; p[1] = (v >> 8) & 0xff; }
static void le32(uint8_t *p, uint32_t v) { p[0]=v&0xff; p[1]=(v>>8)&0xff; p[2]=(v>>16)&0xff; p[3]=(v>>24)&0xff; }
static void le64(uint8_t *p, uint64_t v) { for (int i=0;i<8;i++) p[i]=(uint8_t)(v>>(8*i)); }

// 简易 wcwidth：CJK/全角算 2
static int codepoint_width(uint32_t c) {
  if (c == 0) return 0;
  if ((c >= 0x1100 && c <= 0x115F) || (c >= 0x2E80 && c <= 0xA4CF && c != 0x303F) ||
      (c >= 0xAC00 && c <= 0xD7A3) || (c >= 0xF900 && c <= 0xFAFF) ||
      (c >= 0xFE30 && c <= 0xFE6F) || (c >= 0xFF00 && c <= 0xFF60) ||
      (c >= 0xFFE0 && c <= 0xFFE6) || (c >= 0x20000 && c <= 0x3FFFD)) return 2;
  return 1;
}

// ---- 屏操作 ----

static Cell *cur_cell(AppineVt *vt, uint32_t x, uint32_t y) {
  if (x >= vt->cols || y >= vt->rows) return NULL;
  return &vt->screen[y].cells[x];
}

static void cell_clear(Cell *c) { memset(c, 0, sizeof(*c)); }

static void sb_push_top(AppineVt *vt, Row *r) {
  // 顶部活动行滚进历史
  if (vt->sb_cap == 0) {
    vt->sb_cap = 256;
    vt->sb = xrealloc(vt->sb, vt->sb_cap * sizeof(SbRow));
  }
  SbRow s = {0};
  s.cells = malloc(vt->cols * sizeof(Cell));
  s.wrap = r->wrap; s.mark = r->mark;
  memcpy(s.cells, r->cells, vt->cols * sizeof(Cell));
  if (vt->sb_len < vt->sb_cap) {
    vt->sb[(vt->sb_head + vt->sb_len) % vt->sb_cap] = s;
    vt->sb_len++;
  } else {
    free(vt->sb[vt->sb_head].cells);
    vt->sb[vt->sb_head] = s;
    vt->sb_head = (vt->sb_head + 1) % vt->sb_cap;
    if (vt->viewport > 0) vt->viewport--;
  }
}

static void scroll_up(AppineVt *vt, int n) {
  for (int i = 0; i < n; i++) {
    sb_push_top(vt, &vt->screen[vt->scroll_top]);
    // 顶部行删除，下面上移
    memmove(&vt->screen[vt->scroll_top], &vt->screen[vt->scroll_top + 1],
            (vt->scroll_bot - vt->scroll_top) * sizeof(Row));
    Row *nr = &vt->screen[vt->scroll_bot];
    nr->cells = malloc(vt->cols * sizeof(Cell));
    for (uint32_t x = 0; x < vt->cols; x++) cell_clear(&nr->cells[x]);
    nr->wrap = 0; nr->mark = 0;
    // 选区绝对行号整体上移一行
    if (vt->has_sel) {
      if (vt->sel.start_row > 0) vt->sel.start_row--;
      if (vt->sel.end_row > 0) vt->sel.end_row--;
    }
    // 搜索命中行号同步上移
    for (size_t i = 0; i < vt->sr.rows_len; i++) if (vt->sr.rows[i] > 0) vt->sr.rows[i]--;
  }
}

static void scroll_down(AppineVt *vt, int n) {
  for (int i = 0; i < n; i++) {
    memmove(&vt->screen[vt->scroll_top + 1], &vt->screen[vt->scroll_top],
            (vt->scroll_bot - vt->scroll_top) * sizeof(Row));
    Row *nr = &vt->screen[vt->scroll_top];
    nr->cells = malloc(vt->cols * sizeof(Cell));
    for (uint32_t x = 0; x < vt->cols; x++) cell_clear(&nr->cells[x]);
    nr->wrap = 0; nr->mark = 0;
    if (vt->has_sel) { vt->sel.start_row++; vt->sel.end_row++; }
    for (size_t k = 0; k < vt->sr.rows_len; k++) vt->sr.rows[k]++;
  }
}

static void clear_row(Row *r, uint32_t cols, uint32_t from, uint32_t to) {
  for (uint32_t x = from; x <= to && x < cols; x++) cell_clear(&r->cells[x]);
}

// 视口/绝对行换算：绝对行号空间 0..sb_len+rows-1，活动屏第 y 行 = sb_len + y
static Row *row_at_abs(AppineVt *vt, uint32_t abs, bool *is_sb) {
  if (abs < vt->sb_len) { *is_sb = true; return NULL; } // 调用方自取 sb
  *is_sb = false;
  return &vt->screen[abs - vt->sb_len];
}

// ---- UTF-8 与打印 ----

static void print_codepoint(AppineVt *vt, uint32_t c) {
  if (c == 0) return;
  if (c == '\n' || c == 0x0b || c == 0x0c) { vt->cx = 0; vt->screen[vt->cy].wrap = 0; newline: 
    if (vt->cy == vt->scroll_bot) scroll_up(vt, 1);
    else if (vt->cy + 1 < vt->rows) vt->cy++;
    return;
  }
  if (c == '\r') { vt->cx = 0; vt->screen[vt->cy].wrap = 0; return; }
  if (c == '\t') {
    uint32_t nx = ((vt->cx / 8) + 1) * 8;
    if (nx >= vt->cols) nx = vt->cols - 1;
    vt->cx = nx;
    return;
  }
  if (c == 0x07) { vt->ef.bells++; return; }
  if (c == 0x08) { if (vt->cx > 0) vt->cx--; return; }
  if (c < 0x20 || c == 0x7f) return;

  int w = codepoint_width(c);
  if (vt->cx + (uint32_t)w > vt->cols) {
    // 行尾：自动换行
    if (vt->cy == vt->scroll_bot) scroll_up(vt, 1); else if (vt->cy + 1 < vt->rows) vt->cy++;
    vt->cx = 0;
    vt->screen[vt->cy].wrap = 0;
  }
  Cell *cell = cur_cell(vt, vt->cx, vt->cy);
  if (!cell) return;
  memset(cell, 0, sizeof(*cell));
  cell->n = 1; cell->cp[0] = c;
  cell->fg = vt->cur_fg; cell->bg = vt->cur_bg; cell->attrs = vt->cur_attrs;
  cell->link = vt->cur_link;
  if (w == 2) {
    cell->attrs = (cell->attrs & ~ATTR_WIDTH_MASK) | (WIDTH_WIDE << 12);
    if (vt->cx + 1 < vt->cols) {
      Cell *t = cur_cell(vt, vt->cx + 1, vt->cy);
      memset(t, 0, sizeof(*t));
      t->fg = vt->cur_fg; t->bg = vt->cur_bg; t->attrs = vt->cur_attrs;
      t->attrs = (t->attrs & ~ATTR_WIDTH_MASK) | (WIDTH_TAIL << 12);
      t->link = vt->cur_link;
    }
  }
  vt->cx++;
  if (vt->cx >= vt->cols) vt->cx = vt->cols - 1; // wrap 由下一个 print 触发（简化）
}

static void print_utf8(AppineVt *vt, uint32_t cp) {
  print_codepoint(vt, cp);
}

// ---- SGR ----

static uint32_t argb(uint32_t r, uint32_t g, uint32_t b) {
  return 0xff000000u | (r << 16) | (g << 8) | b;
}

static void sgr_apply(AppineVt *vt, int *args, int n) {
  if (n == 0) { vt->cur_attrs = 0; vt->cur_fg = 0; vt->cur_bg = 0; return; }
  for (int i = 0; i < n; i++) {
    int a = args[i];
    int sub = 0;
    if (i + 1 < n && args[i + 1] >= 0) { /* look ahead handled in specific cases */ }
    if (a == 0) { vt->cur_attrs = 0; vt->cur_fg = 0; vt->cur_bg = 0; }
    else if (a == 1) vt->cur_attrs |= ATTR_BOLD;
    else if (a == 2) vt->cur_attrs |= ATTR_FAINT;
    else if (a == 3) vt->cur_attrs |= ATTR_ITALIC;
    else if (a == 4) { vt->cur_attrs = (vt->cur_attrs & ~ATTR_UNDERLINE_MASK) | (1u << 8);
                       if (i + 1 < n && args[i+1] >= 1 && args[i+1] <= 5) { int s = args[++i];
                         uint32_t u = s==1?1:s==2?2:s==3?3:s==4?4:5; vt->cur_attrs = (vt->cur_attrs & ~ATTR_UNDERLINE_MASK) | (u<<8); } }
    else if (a == 5 || a == 6) vt->cur_attrs |= ATTR_BLINK;
    else if (a == 7) vt->cur_attrs |= ATTR_INVERSE;
    else if (a == 8) vt->cur_attrs |= ATTR_INVISIBLE;
    else if (a == 9) vt->cur_attrs |= ATTR_STRIKE;
    else if (a == 21) vt->cur_attrs = (vt->cur_attrs & ~ATTR_UNDERLINE_MASK) | (2u << 8);
    else if (a == 22) vt->cur_attrs &= ~(ATTR_BOLD | ATTR_FAINT);
    else if (a == 23) vt->cur_attrs &= ~ATTR_ITALIC;
    else if (a == 24) vt->cur_attrs &= ~ATTR_UNDERLINE_MASK;
    else if (a == 25) vt->cur_attrs &= ~ATTR_BLINK;
    else if (a == 27) vt->cur_attrs &= ~ATTR_INVERSE;
    else if (a == 28) vt->cur_attrs &= ~ATTR_INVISIBLE;
    else if (a == 29) vt->cur_attrs &= ~ATTR_STRIKE;
    else if (a == 53) vt->cur_attrs |= ATTR_OVERLINE;
    else if (a == 55) vt->cur_attrs &= ~ATTR_OVERLINE;
    else if (a >= 30 && a <= 37) vt->cur_fg = vt->palette[a - 30];
    else if (a == 38 || a == 48) {
      bool fg = a == 38;
      uint32_t col = 0;
      if (i + 1 < n && args[i+1] == 5 && i + 2 < n) { col = vt->palette[args[i+2] & 0xff]; i += 2; }
      else if (i + 2 < n && args[i+1] == 2 && i + 4 < n) { col = argb(args[i+2]&0xff, args[i+3]&0xff, args[i+4]&0xff); i += 4; }
      else break;
      if (fg) vt->cur_fg = col; else vt->cur_bg = col;
    }
    else if (a == 39) vt->cur_fg = 0;
    else if (a == 49) vt->cur_bg = 0;
    else if (a >= 90 && a <= 97) vt->cur_fg = vt->palette[a - 90 + 8];
    else if (a >= 40 && a <= 47) vt->cur_bg = vt->palette[a - 40];
    else if (a >= 100 && a <= 107) vt->cur_bg = vt->palette[a - 100 + 8];
  }
}

// ---- OSC / 效果 ----

static void osc_dispatch(AppineVt *vt, const char *s, size_t n) {
  // OSC <num> ; <data>
  char num[16]; size_t i = 0;
  while (i < n && s[i] >= '0' && s[i] <= '9' && i < sizeof(num) - 1) { num[i] = s[i]; i++; }
  num[i] = 0;
  int code = atoi(num);
  const char *data = (i < n && s[i] == ';') ? s + i + 1 : "";
  size_t dl = (i < n && s[i] == ';') ? n - i - 1 : 0;
  Effects *ef = &vt->ef;
  switch (code) {
    case 0: case 2: {
      free(vt->title);
      vt->title = malloc(dl + 1); memcpy(vt->title, data, dl); vt->title[dl] = 0;
      vt->title_len = dl; vt->title_changed = true;
      break;
    }
    case 7: /* OSC 7 cwd：忽略 */ break;
    case 9: { // 通知：9;<body> 或 9;4;<state>;<progress>;<title?>;<body?>
      if (dl >= 2 && data[0] == '4' && data[1] == ';') {
        // OSC 9;4
        const char *rest = data + 2; size_t rl = dl - 2;
        int state = -1, prog = -1; const char *t = NULL, *b = NULL; size_t tl2 = 0, bl = 0;
        // state;progress;title;body
        size_t p1 = 0; while (p1 < rl && rest[p1] != ';') p1++;
        if (p1 < rl) {
          state = atoi(rest);
          size_t p2 = p1 + 1; size_t st2 = p2;
          while (p2 < rl && rest[p2] != ';') p2++;
          if (p2 > st2) prog = atoi(rest + st2);
          if (p2 < rl) {
            size_t p3 = p2 + 1; size_t st3 = p3;
            while (p3 < rl && rest[p3] != ';') p3++;
            t = rest + st3; tl2 = p3 - st3;
            if (p3 < rl) { b = rest + p3 + 1; bl = rl - p3 - 1; }
          }
        }
        if (state == 0 || state == 3) { ef->progress_state = -1; ef->progress = -1; }
        else { ef->progress_state = state; ef->progress = prog; }
        (void)t; (void)b;
      } else if (dl) {
        free(ef->body);
        ef->body = malloc(dl + 1); memcpy(ef->body, data, dl); ef->body[dl] = 0;
        ef->body_len = dl;
        free(ef->title); ef->title = NULL; ef->title_len = 0;
        ef->notified = true;
      }
      break;
    }
    case 10: case 11: { // OSC 10/11 查询 → 回复当前色
      if (dl >= 1 && data[0] == '?') {
        uint32_t c = code == 10 ? vt->fg_default : vt->bg_default;
        char r[32];
        int rn = snprintf(r, sizeof(r), "\x1b]%d;rgb:%02x%02x/%02x%02x/%02x%02x\x07", code,
                          (c >> 16) & 0xff, (c >> 16) & 0xff, (c >> 8) & 0xff, (c >> 8) & 0xff, c & 0xff, c & 0xff);
        reply_push(vt, r, (size_t)rn);
      } else if (dl >= 12 && data[0] == 'r' && data[1] == 'g' && data[2] == 'b') {
        // rgb:RR/GG/BB（十六进制，任意位长，取前两位）
        int ri = 4, gi = 7, bi = 10;
        if (dl >= bi + 2) {
          unsigned rr, gg, bb;
          if (sscanf(data + ri, "%2x", &rr) == 1 && sscanf(data + gi, "%2x", &gg) == 1 && sscanf(data + bi, "%2x", &bb) == 1) {
            uint32_t c = argb(rr, gg, bb);
            if (code == 10) vt->fg_default = c; else vt->bg_default = c;
          }
        }
      }
      break;
    }
    case 12: { // 光标色
      if (dl >= 1 && data[0] == '?') {
        char r[32];
        uint32_t c = vt->cursor_color ? vt->cursor_color : vt->fg_default;
        int rn = snprintf(r, sizeof(r), "\x1b]12;rgb:%02x%02x/%02x%02x/%02x%02x\x07",
                          (c>>16)&0xff,(c>>16)&0xff,(c>>8)&0xff,(c>>8)&0xff,c&0xff,c&0xff);
        reply_push(vt, r, (size_t)rn);
      } else vt->cursor_color = 0; // 简化：不支持设置
      break;
    }
    case 52: { // 剪贴板：52;c;<data>
      if (dl >= 4 && (data[0] == 'c' || data[1] == 'c')) {
        const char *sc = strchr(data, ';');
        if (sc && sc + 1 < data + dl) {
          const char *b64 = sc + 1; size_t bl = dl - (size_t)(b64 - data);
          if (bl == 1 && b64[0] == '?') { // 请求读
            ef->clipboard_reads++; ef->clipboard_read_kind = 1;
            ef->clipboard_generation++;
          } else {
            // base64 解码
            static const char *T = "ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
            uint8_t *out = malloc(bl); size_t o = 0; uint32_t acc = 0; int bits = 0;
            for (size_t k = 0; k < bl; k++) {
              const char *q = memchr(T, b64[k], 64);
              if (!q || b64[k] == '=') break;
              acc = (acc << 6) | (uint32_t)(q - T); bits += 6;
              if (bits >= 8) { bits -= 8; out[o++] = (uint8_t)(acc >> bits); }
            }
            free(ef->clip);
            ef->clip = out; ef->clip_len = o;
            ef->clipboard = APPINE_CLIPBOARD_TEXT;
            ef->clipboard_reset = false;
          }
        }
      }
      break;
    }
    case 110: case 111: ef->clipboard = APPINE_CLIPBOARD_CLEAR; ef->clipboard_reset = true; ef->clipboard_generation++; break;
    case 133: { // shell 集成提示符标记
      if (dl >= 1) {
        char kind = data[0];
        uint32_t absy = vt->sb_len + vt->cy;
        if (kind == 'A') vt->screen[vt->cy].mark = 1;
        else if (kind == 'D') {
          vt->screen[vt->cy].mark = 2;
          // D 后可能带 ;<exit>
          if (dl >= 3 && data[1] == ';') {
            ef->command_finished = true;
            if (memchr(data + 2, ':', dl - 2)) { ef->command_has_exit = true; ef->command_exit = atoi(data + 2); }
            else { ef->command_has_exit = false; }
            ef->command_ms = 0;
          }
        }
        (void)absy;
      }
      break;
    }
    case 1337: case 8: {
      if (code == 8 && dl >= 2 && data[0] == ';' == 0) { /* OSC 8 ;params;uri */ }
      if (code == 8) {
        // 8;params;URI
        const char *sc1 = memchr(data, ';', dl);
        if (sc1) {
          const char *uri = sc1 + 1; size_t ul = dl - (size_t)(sc1 - data) - 1;
          if (ul == 0) vt->cur_link = 0;
          else {
            if (vt->links_len == vt->links_cap) {
              vt->links_cap = vt->links_cap ? vt->links_cap * 2 : 8;
              vt->links = xrealloc(vt->links, vt->links_cap * sizeof(char *));
            }
            char *u = malloc(ul + 1); memcpy(u, uri, ul); u[ul] = 0;
            vt->links[vt->links_len] = u;
            vt->cur_link = (uint16_t)(vt->links_len + 1); vt->links_len++;
          }
        }
      }
      break;
    }
    case 777: { // 通知（rxvt 风格 777;notify;Title;Body）
      if (dl > 7 && memcmp(data, "notify;", 7) == 0) {
        const char *t = data + 7; const char *sc = memchr(t, ';', dl - 7);
        if (sc) {
          free(ef->title); free(ef->body);
          size_t tl2 = (size_t)(sc - t);
          ef->title = malloc(tl2 + 1); memcpy(ef->title, t, tl2); ef->title[tl2] = 0; ef->title_len = tl2;
          size_t bl = dl - (size_t)(sc - data) - 1;
          ef->body = malloc(bl + 1); memcpy(ef->body, sc + 1, bl); ef->body[bl] = 0; ef->body_len = bl;
          ef->notified = true;
        }
      }
      break;
    }
    case 22: /* 指针形状：忽略 */ break;
    case 5522: /* Kitty paste：忽略 */ break;
    default: break;
  }
}

// ---- CSI ----

static int csi_args(const char *b, int n, int *args, int max, int deflt) {
  int k = 0;
  int val = -1; bool any = false;
  for (int i = 0; i <= n; i++) {
    char c = i < n ? b[i] : ';';
    if (i == n && k > 0 && !any) break;
    if (c >= '0' && c <= '9') { val = (val < 0 ? 0 : val) * 10 + (c - '0'); any = true; }
    else if (c == ':' ) { /* 子参数：忽略 */ }
    else { // ';' 或末尾
      if (k < max) args[k++] = any ? val : deflt;
      val = -1; any = false;
    }
  }
  return k;
}

static void csi_dispatch(AppineVt *vt, char priv, bool query, const char *b, int n, char final) {
  int args[24];
  int an = csi_args(b, n, args, 24, 0);
  int a0 = an > 0 ? args[0] : 0;
  int d1 = a0 == 0 ? 1 : a0;
  Effects *ef = &vt->ef;
  if (priv == '?') {
    switch (final) {
      case 'h': case 'l': {
        bool on = final == 'h';
        for (int i = 0; i < an; i++) {
          switch (args[i]) {
            case 1: vt->app_cursor = on; break;
            case 6: break;
            case 25: vt->cursor_visible = on; break;
            case 47: case 1047: {
              if (on != vt->alt) {
                // 切换备用屏（简化：备用屏内容不保留，直接清屏）
                vt->alt = on;
                if (on) { /* 进入备用屏 */ } else { /* 回主屏 */ }
                for (uint32_t y = 0; y < vt->rows; y++) { clear_row(&vt->screen[y], vt->cols, 0, vt->cols - 1); vt->screen[y].wrap = 0; vt->screen[y].mark = 0; }
                vt->cx = 0; vt->cy = 0; vt->viewport = vt->sb_len;
              }
              break;
            }
            case 1049: {
              if (on != vt->alt) {
                vt->alt = on;
                // 1049：保存/恢复光标 + 清备用屏
                if (on) { vt->saved.x = vt->cx; vt->saved.y = vt->cy; vt->saved.fg = vt->cur_fg; vt->saved.bg = vt->cur_bg; vt->saved.attrs = vt->cur_attrs; }
                else { vt->cx = vt->saved.x; vt->cy = vt->saved.y; vt->cur_fg = vt->saved.fg; vt->cur_bg = vt->saved.bg; vt->cur_attrs = vt->saved.attrs; }
                for (uint32_t y = 0; y < vt->rows; y++) { clear_row(&vt->screen[y], vt->cols, 0, vt->cols - 1); vt->screen[y].wrap = 0; vt->screen[y].mark = 0; }
                vt->cx = 0; vt->cy = 0; vt->viewport = vt->sb_len;
              }
              break;
            }
            case 1000: case 1002: case 1003: vt->mouse_press = on; vt->mouse_any = on; break;
            case 1006: vt->mouse_sgr = on; break;
            case 1007: vt->alt_scroll = on; break;
            case 1004: vt->focus_events = on; break;
            case 2004: vt->bracket_paste = on; break;
            case 2026: vt->sync_output = on; break;
            case 5: case 4: break;
            default: break;
          }
          if (query) {
            char r[24];
            int rn = snprintf(r, sizeof(r), "\x1b[?%d;%d$y", args[i], on ? 1 : 2);
            reply_push(vt, r, (size_t)rn);
          }
        }
        break;
      }
      case 'n': {
        if (a0 == 996) { // 颜色方案查询
          char r[64];
          int rn = snprintf(r, sizeof(r), "\x1b[?997;n%s\x1b\\", vt->light ? "1" : "2");
          reply_push(vt, "\x1b[?996;1$y", 10);
          (void)r; (void)rn;
        }
        break;
      }
      case 'p': break; // DECRQM 简化
      case 'c': { // DA
        const char *r = "\x1b[?6c";
        reply_push(vt, r, 5);
        break;
      }
      default: break;
    }
    return;
  }
  switch (final) {
    case 'A': { uint32_t t = vt->cy > (uint32_t)d1 ? vt->cy - (uint32_t)d1 : 0; vt->cy = t; vt->screen[vt->cy].wrap = 0; break; }
    case 'B': case 'e': { uint32_t t = vt->cy + (uint32_t)d1; vt->cy = t < vt->rows ? t : vt->rows - 1; break; }
    case 'C': { uint32_t t = vt->cx + (uint32_t)d1; vt->cx = t < vt->cols ? t : vt->cols - 1; break; }
    case 'D': { uint32_t t = vt->cx > (uint32_t)d1 ? vt->cx - (uint32_t)d1 : 0; vt->cx = t; break; }
    case 'E': { uint32_t t = vt->cy + (uint32_t)d1; vt->cy = t < vt->rows ? t : vt->rows - 1; vt->cx = 0; break; }
    case 'F': { uint32_t t = vt->cy > (uint32_t)d1 ? vt->cy - (uint32_t)d1 : 0; vt->cy = t; vt->cx = 0; break; }
    case 'G': case '`': { uint32_t t = (uint32_t)(d1 - 1); vt->cx = t < vt->cols ? t : vt->cols - 1; break; }
    case 'd': { uint32_t t = (uint32_t)(d1 - 1); vt->cy = t < vt->rows ? t : vt->rows - 1; break; }
    case 'H': case 'f': {
      uint32_t y = (uint32_t)(d1 - 1);
      int x = an > 1 ? args[1] : 1;
      uint32_t xx = (uint32_t)(x < 1 ? 1 : x) - 1;
      vt->cy = y < vt->rows ? y : vt->rows - 1;
      vt->cx = xx < vt->cols ? xx : vt->cols - 1;
      break;
    }
    case 'J': {
      uint32_t y = vt->cy;
      if (a0 == 0) { clear_row(&vt->screen[y], vt->cols, vt->cx, vt->cols - 1);
                    for (uint32_t yy = y + 1; yy < vt->rows; yy++) clear_row(&vt->screen[yy], vt->cols, 0, vt->cols - 1); }
      else if (a0 == 1) { clear_row(&vt->screen[y], vt->cols, 0, vt->cx);
                          for (uint32_t yy = 0; yy < y; yy++) clear_row(&vt->screen[yy], vt->cols, 0, vt->cols - 1); }
      else { for (uint32_t yy = 0; yy < vt->rows; yy++) clear_row(&vt->screen[yy], vt->cols, 0, vt->cols - 1);
             if (a0 == 3) { /* 清滚动回看 */ 
               for (size_t i = 0; i < vt->sb_len; i++) free(vt->sb[(vt->sb_head + i) % vt->sb_cap].cells);
               vt->sb_len = 0; vt->sb_head = 0; vt->viewport = 0; vt->has_sel = false;
             } }
      break;
    }
    case 'K': {
      uint32_t y = vt->cy;
      if (a0 == 0) clear_row(&vt->screen[y], vt->cols, vt->cx, vt->cols - 1);
      else if (a0 == 1) clear_row(&vt->screen[y], vt->cols, 0, vt->cx);
      else clear_row(&vt->screen[y], vt->cols, 0, vt->cols - 1);
      break;
    }
    case 'L': { int n2 = d1; for (int i = 0; i < n2 && vt->cy <= vt->scroll_bot; i++) {
        memmove(&vt->screen[vt->cy + 1], &vt->screen[vt->cy], (vt->scroll_bot - vt->cy) * sizeof(Row));
        Row *nr = &vt->screen[vt->cy]; nr->cells = malloc(vt->cols * sizeof(Cell));
        for (uint32_t x = 0; x < vt->cols; x++) cell_clear(&nr->cells[x]); nr->wrap = 0; nr->mark = 0; } break; }
    case 'M': { int n2 = d1; for (int i = 0; i < n2 && vt->cy <= vt->scroll_bot; i++) {
        free(vt->screen[vt->cy].cells);
        memmove(&vt->screen[vt->cy], &vt->screen[vt->cy + 1], (vt->scroll_bot - vt->cy) * sizeof(Row));
        Row *nr = &vt->screen[vt->scroll_bot]; nr->cells = malloc(vt->cols * sizeof(Cell));
        for (uint32_t x = 0; x < vt->cols; x++) cell_clear(&nr->cells[x]); nr->wrap = 0; nr->mark = 0; } break; }
    case 'P': { uint32_t n2 = (uint32_t)d1;
      Row *r = &vt->screen[vt->cy];
      for (uint32_t x = vt->cx; x + n2 < vt->cols; x++) r->cells[x] = r->cells[x + n2];
      clear_row(r, vt->cols, vt->cols > n2 ? vt->cols - n2 : 0, vt->cols - 1);
      break; }
    case 'X': { clear_row(&vt->screen[vt->cy], vt->cols, vt->cx, vt->cx + (uint32_t)d1 - 1); break; }
    case '@': { uint32_t n2 = (uint32_t)d1;
      Row *r = &vt->screen[vt->cy];
      for (uint32_t x = vt->cols; x-- > vt->cx + n2;) if (x >= n2) r->cells[x] = r->cells[x - n2];
      clear_row(r, vt->cols, vt->cx, vt->cx + n2 - 1);
      break; }
    case 'S': scroll_up(vt, d1); break;
    case 'T': scroll_down(vt, d1); break;
    case 'm': sgr_apply(vt, args, an); break;
    case 'h': case 'l': if (priv == 0) { /* ANSI 模式：忽略 */ } break;
    case 'r': {
      uint32_t t = (uint32_t)(a0 < 1 ? 1 : a0) - 1;
      uint32_t b2 = (uint32_t)(an > 1 && args[1] >= 1 ? args[1] : (int)vt->rows) - 1;
      if (t < b2 && b2 < vt->rows) { vt->scroll_top = (uint16_t)t; vt->scroll_bot = (uint16_t)b2; }
      else { vt->scroll_top = 0; vt->scroll_bot = (uint16_t)(vt->rows - 1); }
      vt->cx = 0; vt->cy = vt->scroll_top;
      break;
    }
    case 's': vt->saved.x = vt->cx; vt->saved.y = vt->cy; vt->saved.fg = vt->cur_fg; vt->saved.bg = vt->cur_bg; vt->saved.attrs = vt->cur_attrs; break;
    case 'u': vt->cx = vt->saved.x; vt->cy = vt->saved.y; vt->cur_fg = vt->saved.fg; vt->cur_bg = vt->saved.bg; vt->cur_attrs = vt->saved.attrs; break;
    case 'n': {
      if (a0 == 6) { char r[24]; int rn = snprintf(r, sizeof(r), "\x1b[%d;%dR", vt->cy + 1, vt->cx + 1); reply_push(vt, r, (size_t)rn); }
      else if (a0 == 5) reply_push(vt, "\x1b[0n", 4);
      else if (a0 == 2066) { // 像素坐标查询
        char r[40];
        int rn = snprintf(r, sizeof(r), "\x1b[3;%d;%dt", (vt->cx + 1) * (int)vt->cw, (vt->cy + 1) * (int)vt->ch);
        reply_push(vt, r, (size_t)rn);
      }
      break;
    }
    case 'c': { const char *r = "\x1b[?61;22c"; reply_push(vt, r, 8); break; }
    case 't': break;
    case 'q': break; // DECSCUSR 简化：不换样式
    default: break;
  }
}

// ---- feed 主入口 ----

static void feed_byte(AppineVt *vt, uint8_t c) {
  switch (vt->state) {
    case 4: { // utf8
      vt->utf[vt->utf_n++] = c;
      if (vt->utf_n < vt->utf_need) return;
      uint32_t cp = 0;
      uint8_t *u = vt->utf;
      if (vt->utf_need == 2) cp = ((u[0] & 0x1f) << 6) | (u[1] & 0x3f);
      else if (vt->utf_need == 3) cp = ((u[0] & 0x0f) << 12) | ((u[1] & 0x3f) << 6) | (u[2] & 0x3f);
      else cp = ((u[0] & 0x07) << 18) | ((u[1] & 0x3f) << 12) | ((u[2] & 0x3f) << 6) | (u[3] & 0x3f);
      vt->state = 0;
      print_utf8(vt, cp);
      return;
    }
    case 0: {
      if (c == 0x1b) { vt->state = 1; return; }
      if (c < 0x80) { print_codepoint(vt, c); return; }
      int need = (c & 0xE0) == 0xC0 ? 2 : (c & 0xF0) == 0xE0 ? 3 : (c & 0xF8) == 0xF0 ? 4 : 1;
      if (need == 1) { return; } // 坏字节
      vt->utf_need = need; vt->utf_n = 1; vt->utf[0] = c; vt->state = 4;
      return;
    }
    case 1: { // esc
      if (c == '[') { vt->state = 2; vt->csi_n = 0; vt->csi_priv = 0; vt->csi_query = false; vt->csi_inter = 0; return; }
      if (c == ']') { vt->state = 3; vt->osc_n = 0; vt->osc_esc = 0; return; }
      if (c == 'P') { vt->state = 5; return; } // DCS：吞到 ST
      if (c == '_' || c == '^') { vt->state = 5; return; }
      switch (c) {
        case '7': vt->saved.x = vt->cx; vt->saved.y = vt->cy; vt->saved.fg = vt->cur_fg; vt->saved.bg = vt->cur_bg; vt->saved.attrs = vt->cur_attrs; break;
        case '8': vt->cx = vt->saved.x; vt->cy = vt->saved.y; vt->cur_fg = vt->saved.fg; vt->cur_bg = vt->saved.bg; vt->cur_attrs = vt->saved.attrs; break;
        case 'c': { // RIS
          for (uint32_t y = 0; y < vt->rows; y++) { clear_row(&vt->screen[y], vt->cols, 0, vt->cols - 1); vt->screen[y].wrap = 0; vt->screen[y].mark = 0; }
          vt->cx = 0; vt->cy = 0; vt->cur_attrs = 0; vt->cur_fg = 0; vt->cur_bg = 0;
          vt->scroll_top = 0; vt->scroll_bot = (uint16_t)(vt->rows - 1); vt->cursor_visible = true;
          vt->app_cursor = false; vt->mouse_any = vt->mouse_press = vt->mouse_motion = vt->mouse_sgr = false;
          vt->bracket_paste = false; vt->focus_events = false; vt->alt = false; vt->alt_scroll = false;
          break;
        }
        case 'D': if (vt->cy == vt->scroll_bot) scroll_up(vt, 1); else if (vt->cy + 1 < vt->rows) vt->cy++; break;
        case 'M': if (vt->cy == vt->scroll_top) scroll_down(vt, 1); else if (vt->cy > 0) vt->cy--; break;
        case 'E': vt->cx = 0; if (vt->cy == vt->scroll_bot) scroll_up(vt, 1); else if (vt->cy + 1 < vt->rows) vt->cy++; break;
        case 'H': break;
        default: break;
      }
      vt->state = 0;
      return;
    }
    case 2: { // csi
      if (c >= '0' && c <= '9') { if (vt->csi_n < (int)sizeof(vt->csi_buf)) vt->csi_buf[vt->csi_n++] = (char)c; return; }
      if (c == ';' || c == ':') { if (vt->csi_n < (int)sizeof(vt->csi_buf)) vt->csi_buf[vt->csi_n++] = ';'; return; }
      if (c == '?' || c == '>' || c == '<' || c == '=') { if (vt->csi_n == 0) vt->csi_priv = c; return; }
      if (c == '$' || c == ' ' || c == '"' || c == '\'') { vt->csi_inter = c; return; }
      if (c >= 0x40 && c <= 0x7e) {
        char final = (char)c;
        if (vt->csi_priv == '?') {
          // h/l 的参数已收
          csi_dispatch(vt, '?', vt->csi_inter == '$', vt->csi_buf, vt->csi_n, final);
        } else {
          csi_dispatch(vt, 0, vt->csi_inter == '$', vt->csi_buf, vt->csi_n, final);
        }
        vt->state = 0;
        return;
      }
      if (c == 0x1b) { vt->state = 1; return; }
      return; // 忽略其它
    }
    case 3: { // osc
      if (vt->osc_esc == 1) {
        if (c == '\\') { osc_dispatch(vt, vt->osc_buf, (size_t)vt->osc_n); vt->state = 0; }
        else { // BEL 后还有字符：放弃
          vt->osc_esc = 0;
        }
        return;
      }
      if (c == 0x07) { osc_dispatch(vt, vt->osc_buf, (size_t)vt->osc_n); vt->state = 0; return; }
      if (c == 0x1b) { vt->osc_esc = 1; return; }
      if (vt->osc_n < (int)sizeof(vt->osc_buf) - 1) vt->osc_buf[vt->osc_n++] = (char)c;
      return;
    }
    case 5: { // DCS/APC/PM：吞到 ST（ESC \）或 BEL
      if (vt->osc_esc == 1) { if (c == '\\') vt->state = 0; vt->osc_esc = (c == 0x1b) ? 1 : 0; return; }
      if (c == 0x07) { vt->state = 0; return; }
      if (c == 0x1b) { vt->osc_esc = 1; return; }
      return;
    }
  }
}

void appine_vt_feed(AppineVt *vt, const uint8_t *data, size_t len, bool background) {
  if (!vt || !data) return;
  (void)background;
  for (size_t i = 0; i < len; i++) feed_byte(vt, data[i]);
}

// ---- API ----

static uint32_t palette_default[16] = {
  0xff5c5c5c, 0xffc73a3a, 0xff429a41, 0xffc0a400, 0xff3f71b6, 0xffa53030, 0xff3f96a6, 0xffbcbcc0,
  0xff79797f, 0xffe85454, 0xff61b0b2, 0xffd8c500, 0xff6a94e9, 0xffe07d7d, 0xff69c3d3, 0xffffffff,
};

static int pal6(int v) { return v == 0 ? 0 : 55 + v * 40; }
static uint32_t le32rd(const uint8_t *p) { return (uint32_t)p[0] | ((uint32_t)p[1] << 8) | ((uint32_t)p[2] << 16) | ((uint32_t)p[3] << 24); }
static uint64_t le64rd(const uint8_t *p) { uint64_t v = 0; for (int i = 0; i < 8; i++) v |= (uint64_t)p[i] << (8 * i); return v; }

AppineVt *appine_vt_new(uint16_t cols, uint16_t rows, uint32_t cell_width, uint32_t cell_height) {
  AppineVt *vt = calloc(1, sizeof(AppineVt));
  if (!vt) return NULL;
  vt->cols = cols ? cols : 1; vt->rows = rows ? rows : 1;
  vt->cw = cell_width ? cell_width : 8; vt->ch = cell_height ? cell_height : 16;
  vt->fg_default = 0xff4c4f69; vt->bg_default = 0xffeff1f5; // 浅色起步
  vt->cursor_visible = true; vt->cursor_style_app = 1;
  vt->scroll_top = 0; vt->scroll_bot = (uint16_t)(vt->rows - 1);
  for (int i = 0; i < 256; i++) {
    if (i < 16) vt->palette[i] = palette_default[i];
    else if (i < 232) { // 6x6x6
      int k = i - 16; int r = k / 36, g = (k / 6) % 6, b = k % 6;
      vt->palette[i] = argb((uint32_t)pal6(r) & 0xff, (uint32_t)pal6(g) & 0xff, (uint32_t)pal6(b) & 0xff);
    } else { int v = 8 + (i - 232) * 10; vt->palette[i] = argb((uint32_t)v, (uint32_t)v, (uint32_t)v); }
  }
  vt->screen = calloc(vt->rows, sizeof(Row));
  for (uint32_t y = 0; y < vt->rows; y++) {
    vt->screen[y].cells = calloc(vt->cols, sizeof(Cell));
  }
  return vt;
}

void appine_vt_free(AppineVt *vt) {
  if (!vt) return;
  for (uint32_t y = 0; y < vt->rows; y++) free(vt->screen[y].cells);
  free(vt->screen);
  for (size_t i = 0; i < vt->sb_len; i++) free(vt->sb[(vt->sb_head + i) % vt->sb_cap].cells);
  free(vt->sb);
  free(vt->replies);
  free(vt->title);
  free(vt->ef.clip); free(vt->ef.title); free(vt->ef.body); free(vt->ef.statuses);
  free(vt->sr.needle); free(vt->sr.rows);
  for (size_t i = 0; i < vt->links_len; i++) free(vt->links[i]);
  free(vt->links);
  free(vt);
}

void appine_vt_set_cursor(AppineVt *vt, int32_t style, bool blink) {
  if (!vt) return;
  vt->cursor_style_override = style;
  vt->cursor_blink_override = blink;
}

void appine_vt_set_theme(AppineVt *vt, bool light) {
  if (!vt) return;
  vt->light = light;
  vt->fg_default = light ? 0xff4c4f69 : 0xffcdd6f4;
  vt->bg_default = light ? 0xffeff1f5 : 0xff1e1e2e;
  static const uint32_t dark16[16] = {
    0xff45475a, 0xfff38ba8, 0xffa6e3a1, 0xfff9e2af, 0xff89b4fa, 0xfff5c2e7, 0xff94e2d5, 0xffbac2de,
    0xff585b70, 0xffef9f76, 0xffa6e3a1, 0xfff9e2af, 0xff89b4fa, 0xfff5c2e7, 0xff94e2d5, 0xffa6adc8,
  };
  for (int i = 0; i < 16; i++) vt->palette[i] = light ? palette_default[i] : dark16[i];
}

const uint8_t *appine_vt_take_replies(AppineVt *vt, size_t *len) {
  if (!vt) { *len = 0; return NULL; }
  *len = vt->replies_len;
  vt->replies_len = 0;
  vt->replies_valid = false;
  return vt->replies;
}

void appine_vt_set_password_input(AppineVt *vt, bool on) { if (vt) vt->password_input = on; }

void appine_vt_resize(AppineVt *vt, uint16_t cols, uint16_t rows, uint32_t cell_width, uint32_t cell_height) {
  if (!vt) return;
  uint16_t oc = vt->cols, or_ = vt->rows;
  uint16_t nc = cols ? cols : 1, nr = rows ? rows : 1;
  vt->cw = cell_width ? cell_width : vt->cw; vt->ch = cell_height ? cell_height : vt->ch;
  if (nc == oc && nr == or_) return;
  // 重建活动屏（简化：内容尽量保留左上区域）
  Row *ns = calloc(nr, sizeof(Row));
  for (uint32_t y = 0; y < nr; y++) {
    ns[y].cells = calloc(nc, sizeof(Cell));
    if (y < or_) {
      memcpy(ns[y].cells, vt->screen[y].cells, (nc < oc ? nc : oc) * sizeof(Cell));
      ns[y].wrap = 0;
      free(vt->screen[y].cells);
    }
  }
  free(vt->screen);
  vt->screen = ns;
  vt->cols = nc; vt->rows = nr;
  if (vt->cx >= nc) vt->cx = nc - 1;
  if (vt->cy >= nr) vt->cy = nr - 1;
  vt->scroll_top = 0; vt->scroll_bot = (uint16_t)(nr - 1);
  vt->viewport = vt->sb_len;
  vt->has_sel = false;
}

bool appine_vt_at_prompt(AppineVt *vt) {
  if (!vt) return false;
  // 光标在活动屏底部附近，且该行（或其上行）带 prompt 标记
  if (vt->viewport != vt->sb_len) return false;
  for (uint32_t y = vt->cy; y > 0 && y + 3 > vt->cy; y--) {
    if (vt->screen[y].mark) return true;
  }
  return vt->screen[vt->cy].mark != 0;
}

bool appine_vt_is_alternate(AppineVt *vt) { return vt ? vt->alt : false; }

int32_t appine_vt_prompt_mode(AppineVt *vt) {
  if (!vt) return APPINE_PROMPT_NONE;
  // 有 prompt 标记即认为 shell 在读命令
  for (uint32_t y = 0; y < vt->rows; y++) if (vt->screen[y].mark == 1) return APPINE_PROMPT_FULL;
  return APPINE_PROMPT_NONE;
}

void appine_vt_jump_prompt(AppineVt *vt, int32_t delta) {
  if (!vt) return;
  // 收集活动屏内标记行，跳到上一个/下一个
  uint32_t marks[512]; int n = 0;
  for (uint32_t y = 0; y < vt->rows && n < 512; y++) if (vt->screen[y].mark) marks[n++] = y;
  if (!n) return;
  int cur = 0;
  for (int i = 0; i < n; i++) if (marks[i] <= vt->cy) cur = i;
  int t = cur + (delta > 0 ? 1 : -1);
  if (t < 0) t = 0; if (t >= n) t = n - 1;
  vt->cy = marks[t]; vt->cx = 0;
}

AppineVtRender *appine_vt_render_new(void) { return calloc(1, sizeof(AppineVtRender)); }
void appine_vt_render_free(AppineVtRender *r) {
  if (!r) return;
  free(r->last); free(r->row_dirty); free(r->marks); free(r->buf);
  free(r);
}

// 视口第 y 行 → 行内容（y == rows 为 overscan）
static const Cell *view_row(AppineVt *vt, uint32_t y, SbRow **sbout) {
  uint32_t abs = vt->viewport + y;
  if (abs < vt->sb_len) { if (sbout) *sbout = &vt->sb[(vt->sb_head + abs) % vt->sb_cap]; return vt->sb[(vt->sb_head + abs) % vt->sb_cap].cells; }
  if (sbout) *sbout = NULL;
  uint32_t sy = abs - vt->sb_len;
  if (sy >= vt->rows) return NULL;
  return vt->screen[sy].cells;
}

static bool row_has_mark(AppineVt *vt, uint32_t y) {
  uint32_t abs = vt->viewport + y;
  if (abs < vt->sb_len) return vt->sb[(vt->sb_head + abs) % vt->sb_cap].mark != 0;
  uint32_t sy = abs - vt->sb_len;
  return sy < vt->rows && vt->screen[sy].mark != 0;
}

bool appine_vt_frame_begin(AppineVt *vt, AppineVtRender *r, bool full) {
  if (!vt || !r) return false;
  r->vt = vt; r->full = full;
  if (r->cols != vt->cols || r->rows != vt->rows + 1 || !r->last) {
    free(r->last);
    r->cols = vt->cols; r->rows = vt->rows + 1;
    r->last = calloc((size_t)r->rows * vt->cols, sizeof(Cell));
    r->have_last = false; full = true;
  }
  if (full) r->have_last = false;
  return true;
}

static void enc16(uint8_t **p, uint16_t v) { le16(*p, v); *p += 2; }
static void enc32(uint8_t **p, uint32_t v) { le32(*p, v); *p += 4; }

const uint8_t *appine_vt_frame_end(AppineVtRender *r, size_t *len) {
  if (!r || !r->vt || !len) { if (len) *len = 0; return NULL; }
  AppineVt *vt = r->vt;
  r->len = 0;
  uint8_t h[FRAME_HEADER_BYTES];
  memset(h, 0, sizeof(h));
  uint8_t *hp = h;
  enc16(&hp, vt->cols); enc16(&hp, vt->rows);
  size_t dirty_at = 4;
  *hp++ = 0; // dirty 回填
  uint8_t cursor_style = 1;
  bool blink = vt->cursor_blink_app;
  if (vt->password_input) { cursor_style = 4; blink = false; }
  else if (vt->cursor_style_override >= 0) { cursor_style = (uint8_t)vt->cursor_style_override; blink = vt->cursor_blink_override; }
  else cursor_style = (uint8_t)vt->cursor_style_app;
  bool vis = vt->cursor_visible && vt->viewport == vt->sb_len;
  *hp++ = vis ? 1 : 0;
  *hp++ = cursor_style;
  *hp++ = blink ? 1 : 0;
  enc16(&hp, (uint16_t)vt->cx); enc16(&hp, (uint16_t)vt->cy);
  enc32(&hp, vt->fg_default); enc32(&hp, vt->bg_default); enc32(&hp, vt->cursor_color);
  size_t row_count_at = 24;
  hp += 2; // row_count 回填
  *hp++ = vt->viewport < vt->sb_len ? 0 : 1; // viewport_bottom
  uint8_t flags = 0;
  if (vt->mouse_any) flags |= FLAG_MOUSE;
  if (vt->alt) flags |= FLAG_ALT;
  if (vt->alt_scroll) flags |= FLAG_ALT_SCROLL;
  if (vt->has_sel) flags |= FLAG_SELECTION;
  if (vt->sel.rect) flags |= FLAG_SELECTION_RECT;
  *hp++ = flags;
  // 选区（视口坐标）
  if (vt->has_sel) {
    int32_t s0 = (int32_t)vt->sel.start_row - (int32_t)vt->viewport;
    int32_t s1 = (int32_t)vt->sel.end_row - (int32_t)vt->viewport;
    if (s0 >= 0 && s0 < (int32_t)vt->rows) { enc16(&hp, (uint16_t)vt->sel.start_col); enc16(&hp, (uint16_t)s0); }
    else { enc16(&hp, 0xffff); enc16(&hp, 0xffff); }
    if (s1 >= 0 && s1 < (int32_t)vt->rows) { enc16(&hp, (uint16_t)vt->sel.end_col); enc16(&hp, (uint16_t)s1); }
    else { enc16(&hp, 0xffff); enc16(&hp, 0xffff); }
  } else { hp += 8; }
  enc32(&hp, (uint32_t)(vt->sb_len + vt->rows));
  enc32(&hp, vt->viewport);
  enc32(&hp, vt->rows);
  enc32(&hp, vt->sr.active ? (uint32_t)vt->sr.rows_len : 0);
  enc32(&hp, vt->sr.active && vt->sr.selected >= 0 ? (uint32_t)(vt->sr.rows_len - (size_t)vt->sr.selected) : 0);
  enc16(&hp, 0); // image_count
  *hp++ = vt->viewport < vt->sb_len ? 1 : 0; // overscan
  *hp++ = 0; // pointer
  enc32(&hp, 0); // animation_ms
  buf_put(&r->buf, &r->len, &r->cap, h, FRAME_HEADER_BYTES);

  uint16_t row_count = 0;
  uint8_t dirty = 0;
  for (uint32_t y = 0; y < vt->rows + 1; y++) {
    const Cell *cells = view_row(vt, y, NULL);
    if (!cells && y < vt->rows) continue;
    if (y == vt->rows && vt->viewport >= vt->sb_len) continue; // 无 overscan
    if (y == vt->rows && vt->viewport < vt->sb_len) {
      // overscan 行 = viewport 上一行?（视口上边的一行）
      cells = view_row(vt, vt->rows, NULL);
      if (!cells) continue;
    }
    // 行 dirty 检测
    bool changed = !r->have_last || r->full;
    const Cell *vr = cells;
    if (!changed) {
      Cell *lr = &r->last[(size_t)y * vt->cols];
      if (memcmp(lr, vr, vt->cols * sizeof(Cell)) != 0) changed = true;
      // 选区/搜索标记变化也算
      if (!changed) {
        bool sel_here = false, match_here = false;
        for (uint32_t x = 0; x < vt->cols; x++) {
          uint16_t la = lr[x].attrs, va = vr[x].attrs;
          if (((la ^ va) & (ATTR_MATCH | ATTR_SELECTED_MATCH))) { match_here = true; break; }
        }
        (void)sel_here; (void)match_here;
        // 标记编码在下面重算，这里不比较
      }
    }
    // 重算该行的选区与搜索标记，写进临时 cells（改动副本比较）
    Cell tmp[/*vlc*/1];
    (void)tmp;
    // 计算 selection 区间（本行）
    uint16_t sel_from = 0xffff, sel_to = 0xffff;
    if (vt->has_sel) {
      uint32_t absy = vt->viewport + y;
      bool in = false;
      uint32_t c0 = 0, c1 = 0;
      if (vt->sel.rect) {
        uint32_t r0 = vt->sel.start_row < vt->sel.end_row ? vt->sel.start_row : vt->sel.end_row;
        uint32_t r1 = vt->sel.start_row > vt->sel.end_row ? vt->sel.start_row : vt->sel.end_row;
        if (absy >= r0 && absy <= r1) {
          in = true;
          c0 = vt->sel.start_col < vt->sel.end_col ? vt->sel.start_col : vt->sel.end_col;
          c1 = vt->sel.start_col > vt->sel.end_col ? vt->sel.start_col : vt->sel.end_col;
        }
      } else {
        uint32_t a0r = vt->sel.start_row, a0c = vt->sel.start_col, a1r = vt->sel.end_row, a1c = vt->sel.end_col;
        if (a0r > a1r || (a0r == a1r && a0c > a1c)) {
          uint32_t t = a0r; a0r = a1r; a1r = t;
          t = a0c; a0c = a1c; a1c = t;
        }
        if (absy >= a0r && absy <= a1r) {
          in = true;
          if (absy == a0r) c0 = a0c; else c0 = 0;
          if (absy == a1r) c1 = a1c; else c1 = vt->cols - 1;
        }
      }
      if (in) { sel_from = (uint16_t)c0; sel_to = (uint16_t)c1; }
    }
    // 搜索标记：本行是否命中 / 选中命中
    bool match_row = false, sel_match_row = false;
    if (vt->sr.active) {
      uint32_t absy = vt->viewport + y;
      for (size_t i = 0; i < vt->sr.rows_len; i++) {
        if (vt->sr.rows[i] == absy) { match_row = true; sel_match_row = (vt->sr.selected >= 0 && (size_t)vt->sr.selected == i); break; }
      }
    }
    // 用副本计算 attrs 标记并与 last 比较
    Cell *scratch = malloc(vt->cols * sizeof(Cell));
    memcpy(scratch, vr, vt->cols * sizeof(Cell));
    for (uint32_t x = 0; x < vt->cols; x++) {
      uint16_t a = scratch[x].attrs;
      a &= (uint16_t)~(ATTR_MATCH | ATTR_SELECTED_MATCH);
      if (sel_from != 0xffff && x >= sel_from && x <= sel_to) a |= 0; // 选区不进 attrs（帧另有字段）
      if (match_row) a |= ATTR_MATCH;
      if (sel_match_row) a |= ATTR_SELECTED_MATCH;
      scratch[x].attrs = a;
    }
    if (!changed && r->have_last) {
      Cell *lr = &r->last[(size_t)y * vt->cols];
      if (memcmp(lr, scratch, vt->cols * sizeof(Cell)) != 0) changed = true;
    }
    if (!changed) { free(scratch); continue; }
    free(scratch);
    // 编码行
    uint8_t rh[ROW_HEADER_BYTES];
    uint8_t *rp = rh;
    enc16(&rp, (uint16_t)y);
    // 先算 extra 总数
    uint32_t extras = 0;
    for (uint32_t x = 0; x < vt->cols; x++) {
      const Cell *c = &cells[x];
      if (c->n > 1) extras += c->n - 1;
    }
    le16(rp, (uint16_t)vt->cols); rp += 2;
    le32(rp, extras); rp += 4;
    enc16(&rp, sel_from); enc16(&rp, sel_to);
    buf_put(&r->buf, &r->len, &r->cap, rh, ROW_HEADER_BYTES);
    for (uint32_t x = 0; x < vt->cols; x++) {
      const Cell *c = &cells[x];
      uint16_t a = c->attrs;
      a &= (uint16_t)~(ATTR_MATCH | ATTR_SELECTED_MATCH);
      if (match_row) a |= ATTR_MATCH;
      if (sel_match_row) a |= ATTR_SELECTED_MATCH;
      uint8_t cb[CELL_BYTES];
      uint8_t *cp2 = cb;
      enc32(&cp2, c->n ? c->cp[0] : 0);
      enc32(&cp2, c->fg);
      enc32(&cp2, c->bg);
      enc16(&cp2, a);
      enc16(&cp2, c->n > 1 ? (uint16_t)(c->n - 1) : 0);
      buf_put(&r->buf, &r->len, &r->cap, cb, CELL_BYTES);
      for (int k = 1; k < c->n; k++) {
        uint8_t e4[4]; uint8_t *ep = e4; enc32(&ep, c->cp[k]);
        buf_put(&r->buf, &r->len, &r->cap, e4, 4);
      }
    }
    row_count++;
    dirty = r->full ? 2 : 1;
    memcpy(&r->last[(size_t)y * vt->cols], cells, vt->cols * sizeof(Cell));
    // 把标记也存进 last（下次比较用）
    for (uint32_t x = 0; x < vt->cols; x++) {
      uint16_t a = r->last[(size_t)y * vt->cols + x].attrs;
      a &= (uint16_t)~(ATTR_MATCH | ATTR_SELECTED_MATCH);
      if (match_row) a |= ATTR_MATCH;
      if (sel_match_row) a |= ATTR_SELECTED_MATCH;
      r->last[(size_t)y * vt->cols + x].attrs = a;
    }
  }
  r->have_last = true;
  if (dirty) le16(h + row_count_at, row_count); else le16(h + row_count_at, 0);
  h[dirty_at] = dirty;
  memcpy(r->buf, h, FRAME_HEADER_BYTES);
  *len = r->len;
  return r->len > FRAME_HEADER_BYTES || dirty ? r->buf : NULL;
}

bool appine_vt_image(AppineVt *vt, uint32_t id, uint64_t generation, uint8_t *out,
                     uint32_t width, uint32_t height, size_t stride) {
  (void)vt; (void)id; (void)generation; (void)out; (void)width; (void)height; (void)stride;
  return false; // 无 Kitty 图片
}

// ---- 键盘编码（legacy）----

ptrdiff_t appine_vt_key(AppineVt *vt, int32_t key, uint16_t mods, uint16_t consumed,
                        int32_t action, const uint8_t *text, size_t text_len, uint32_t unshifted,
                        uint8_t *out, size_t cap) {
  if (!vt || action == 0 /*RELEASE*/) return -1;
  (void)consumed;
  size_t n = 0;
  #define PUT(b) do { if (n < cap) out[n] = (uint8_t)(b); n++; } while (0)
  // 修饰键单独按下：不产生输出
  if (key >= 51 && key <= 62) return -1;
  if (action == 2 && (key == 58 || key == 64)) { /* 重复的回车/tab 照发 */ }
  // Ctrl+字母/符号
  if ((mods & 2) && !text && key >= 20 && key <= 45) { PUT((uint8_t)(key - 20 + 1)); return (ptrdiff_t)n; }
  if ((mods & 2) && !text) {
    switch (key) {
      case 63: PUT(0x00); break; // Ctrl+Space
      case 53: PUT(0x08); break; // Ctrl+Backspace
      case 2: PUT(0x1c); break;  // Ctrl+\
      case 3: PUT(0x1b); break;  // Ctrl+[
      case 4: PUT(0x1d); break;  // Ctrl+]
      case 1: PUT(0x1e); break;  // Ctrl+^
      case 46: PUT(0x1f); break; // Ctrl+-
      case 5: PUT(0x00); break;  // Ctrl+,
      default: break;
    }
    if (n) return (ptrdiff_t)n;
  }
  switch (key) {
    case 58: PUT('\r'); return (ptrdiff_t)n;   // Enter
    case 97: PUT('\r'); return (ptrdiff_t)n;   // Numpad Enter
    case 53: PUT(0x7f); return (ptrdiff_t)n;   // Backspace
    case 64: PUT('\t'); return (ptrdiff_t)n;   // Tab
    case 120: PUT(0x1b); return (ptrdiff_t)n;  // Escape
    case 75: { const char *s = vt->app_cursor ? "\x1bOB" : "\x1b[B"; memcpy(out + n, s, 3); n += 3; return (ptrdiff_t)n; }
    case 76: { const char *s = vt->app_cursor ? "\x1bOD" : "\x1b[D"; memcpy(out + n, s, 3); n += 3; return (ptrdiff_t)n; }
    case 77: { const char *s = vt->app_cursor ? "\x1bOC" : "\x1b[C"; memcpy(out + n, s, 3); n += 3; return (ptrdiff_t)n; }
    case 78: { const char *s = vt->app_cursor ? "\x1bOA" : "\x1b[A"; memcpy(out + n, s, 3); n += 3; return (ptrdiff_t)n; }
    case 71: { const char *s = vt->app_cursor ? "\x1bOH" : "\x1b[H"; memcpy(out + n, s, 3); n += 3; return (ptrdiff_t)n; }
    case 69: { const char *s = vt->app_cursor ? "\x1bOF" : "\x1b[F"; memcpy(out + n, s, 3); n += 3; return (ptrdiff_t)n; }
    case 68: { memcpy(out + n, "\x1b[3~", 4); n += 4; return (ptrdiff_t)n; }
    case 72: { memcpy(out + n, "\x1b[2~", 4); n += 4; return (ptrdiff_t)n; }
    case 74: { memcpy(out + n, "\x1b[5~", 4); n += 4; return (ptrdiff_t)n; } // PgUp
    case 73: { memcpy(out + n, "\x1b[6~", 4); n += 4; return (ptrdiff_t)n; } // PgDn
    case 121: { memcpy(out + n, "\x1bOP", 3); n += 3; return (ptrdiff_t)n; } // F1
    case 122: { memcpy(out + n, "\x1bOQ", 3); n += 3; return (ptrdiff_t)n; } // F2
    case 123: { memcpy(out + n, "\x1bOR", 3); n += 3; return (ptrdiff_t)n; } // F3
    case 124: { memcpy(out + n, "\x1bOS", 3); n += 3; return (ptrdiff_t)n; } // F4
    case 125: { memcpy(out + n, "\x1b[15~", 5); n += 5; return (ptrdiff_t)n; }
    case 126: { memcpy(out + n, "\x1b[17~", 5); n += 5; return (ptrdiff_t)n; }
    case 127: { memcpy(out + n, "\x1b[18~", 5); n += 5; return (ptrdiff_t)n; }
    case 128: { memcpy(out + n, "\x1b[19~", 5); n += 5; return (ptrdiff_t)n; }
    case 129: { memcpy(out + n, "\x1b[20~", 5); n += 5; return (ptrdiff_t)n; }
    case 130: { memcpy(out + n, "\x1b[21~", 5); n += 5; return (ptrdiff_t)n; }
    case 131: { memcpy(out + n, "\x1b[23~", 5); n += 5; return (ptrdiff_t)n; }
    case 132: { memcpy(out + n, "\x1b[24~", 5); n += 5; return (ptrdiff_t)n; }
    default: break;
  }
  // 有文本（IME/普通字符）：Alt 前缀 ESC，Ctrl+Shift 组合交给文本
  if (text && text_len) {
    if (mods & 4) PUT(0x1b);
    for (size_t i = 0; i < text_len && n < cap; i++) PUT(text[i]);
    return (ptrdiff_t)n;
  }
  if (unshifted >= 0x20 && unshifted < 0x7f) {
    if (mods & 4) PUT(0x1b);
    PUT(unshifted);
    return (ptrdiff_t)n;
  }
  return -1;
  #undef PUT
}

int32_t appine_vt_paste(AppineVt *vt, const uint8_t *data, size_t len, bool allow_unsafe) {
  if (!vt) return -1;
  (void)allow_unsafe;
  // 简化：直接注入（不问 unsafe），bracketed paste 模式加包裹
  if (vt->bracket_paste) reply_push(vt, "\x1b[200~", 6);
  reply_push(vt, data, len);
  if (vt->bracket_paste) reply_push(vt, "\x1b[201~", 6);
  return 0;
}

ptrdiff_t appine_vt_mouse(AppineVt *vt, int32_t action, int32_t button, uint16_t mods,
                          float x, float y, bool pressed, uint8_t *out, size_t cap) {
  if (!vt || !vt->mouse_any) return -1;
  (void)pressed;
  uint32_t cx = (uint32_t)(x / (float)vt->cw);
  uint32_t cy = (uint32_t)(y / (float)vt->ch);
  if (cx >= vt->cols) cx = vt->cols - 1;
  if (cy >= vt->rows) cy = vt->rows - 1;
  int b = button;
  uint16_t m = mods;
  int code = (b - 1) | ((m & 1) ? 4 : 0) | ((m & 2) ? 8 : 0) | ((m & 4) ? 16 : 0);
  if (action == 2) code |= 32; // motion
  char buf[32];
  char fin = action == 1 ? 'm' : 'M';
  if (vt->mouse_sgr) {
    int rn = snprintf(buf, sizeof(buf), "\x1b[<%d;%u;%u%c", code, cx + 1, cy + 1, fin);
    if ((size_t)rn > cap) return -1;
    memcpy(out, buf, (size_t)rn);
    return rn;
  }
  // X10 编码
  int e = code + 32;
  int px = (int)cx + 33, py = (int)cy + 33;
  if (e > 0xff || px > 0xff || py > 0xff) return -1;
  if (cap < 6) return -1;
  out[0] = 0x1b; out[1] = '['; out[2] = 'M'; out[3] = (uint8_t)e; out[4] = (uint8_t)px; out[5] = (uint8_t)py;
  return 6;
}

bool appine_vt_mouse_shift_capture(AppineVt *vt) { return vt ? vt->mouse_any : false; }

ptrdiff_t appine_vt_focus(AppineVt *vt, bool gained, uint8_t *out, size_t cap) {
  if (!vt || !vt->focus_events) return -1;
  const char *s = gained ? "\x1b[I" : "\x1b[O";
  size_t n = 3;
  if (n > cap) return -1;
  memcpy(out, s, n);
  return (ptrdiff_t)n;
}

void appine_vt_scroll(AppineVt *vt, int32_t delta) {
  if (!vt) return;
  if (delta == 0) { vt->viewport = vt->sb_len; return; }
  int64_t v = (int64_t)vt->viewport + delta;
  if (v < 0) v = 0;
  if (v > (int64_t)vt->sb_len) v = (int64_t)vt->sb_len;
  vt->viewport = (uint32_t)v;
}

// ---- 选区 ----

static uint32_t sel_col(AppineVt *vt, uint32_t x) { return x < vt->cols ? x : vt->cols - 1; }

bool appine_vt_gesture_press(AppineVt *vt, int32_t behavior, uint16_t x, uint16_t y, double px, double py) {
  if (!vt) return false;
  (void)behavior; (void)px; (void)py;
  vt->sel.start_row = vt->viewport + y; vt->sel.start_col = sel_col(vt, x);
  vt->sel.end_row = vt->sel.start_row; vt->sel.end_col = vt->sel.start_col;
  vt->has_sel = true;
  return true;
}
bool appine_vt_gesture_drag(AppineVt *vt, uint16_t x, uint16_t y, double px, double py) {
  if (!vt || !vt->has_sel) return false;
  (void)px; (void)py;
  vt->sel.end_row = vt->viewport + y; vt->sel.end_col = sel_col(vt, x);
  return true;
}
void appine_vt_gesture_end(AppineVt *vt) { (void)vt; }

int32_t appine_vt_mouse_press(AppineVt *vt, uint16_t x, uint16_t y, double px, double py,
                              uint64_t time_ns, uint64_t interval_ns, bool output) {
  if (!vt) return 0;
  (void)px; (void)py; (void)time_ns; (void)interval_ns;
  if (vt->mouse_any) return 1; // 交给 mouse()
  (void)output;
  vt->sel.start_row = vt->viewport + y; vt->sel.start_col = sel_col(vt, x);
  vt->sel.end_row = vt->sel.start_row; vt->sel.end_col = vt->sel.start_col;
  vt->has_sel = true;
  return 2;
}
int32_t appine_vt_mouse_drag(AppineVt *vt, uint16_t x, uint16_t y, double px, double py, bool rectangle) {
  if (!vt || !vt->has_sel) return -1;
  (void)px; (void)py;
  vt->sel.rect = rectangle;
  vt->sel.end_row = vt->viewport + y; vt->sel.end_col = sel_col(vt, x);
  return 2;
}
int32_t appine_vt_mouse_release(AppineVt *vt, int32_t x, int32_t y) {
  if (!vt) return 0;
  if (x >= 0 && y >= 0 && vt->has_sel) { vt->sel.end_row = vt->viewport + (uint32_t)y; vt->sel.end_col = sel_col(vt, (uint32_t)x); }
  return 2;
}

bool appine_vt_select_context(AppineVt *vt, uint16_t x, uint16_t y) { return appine_vt_gesture_press(vt, 1, x, y, 0, 0); }
bool appine_vt_select_grab(AppineVt *vt, bool end) { (void)end; return vt ? vt->has_sel : false; }
bool appine_vt_select_to(AppineVt *vt, uint16_t x, uint16_t y) { return appine_vt_gesture_drag(vt, x, y, 0, 0); }
bool appine_vt_select_adjust(AppineVt *vt, int32_t adjustment) {
  if (!vt || !vt->has_sel) return false;
  switch (adjustment) {
    case 0: if (vt->sel.start_col > 0) vt->sel.start_col--; break;
    case 1: if (vt->sel.start_col + 1 < vt->cols) vt->sel.start_col++; break;
    case 2: if (vt->sel.start_row > 0) vt->sel.start_row--; break;
    case 3: vt->sel.start_row++; break;
    case 4: vt->sel.end_row = vt->sel.start_row; vt->sel.end_col = vt->cols - 1; vt->sel.start_col = 0; break;
    case 5: vt->sel.start_col = 0; vt->sel.end_col = vt->cols - 1; break;
    default: break;
  }
  return true;
}
bool appine_vt_select_rectangle(AppineVt *vt, bool on) { if (!vt) return false; vt->sel.rect = on; return vt->has_sel; }
bool appine_vt_select_all(AppineVt *vt) {
  if (!vt) return false;
  vt->sel.start_row = 0; vt->sel.start_col = 0;
  vt->sel.end_row = vt->sb_len + vt->rows - 1; vt->sel.end_col = vt->cols - 1;
  vt->has_sel = true;
  return true;
}
bool appine_vt_output_at(AppineVt *vt, uint16_t x, uint16_t y) {
  if (!vt) return false;
  uint32_t abs = vt->viewport + y;
  // 该行下面最近一个 output-end 标记之后还有输出？
  for (uint32_t sy = abs < vt->sb_len ? 0 : abs - vt->sb_len; sy < vt->rows; sy++)
    if (vt->screen[sy].mark == 2 && sy * vt->cols + x < vt->rows * vt->cols) return false;
  return true;
  (void)x;
}
bool appine_vt_select_output(AppineVt *vt) {
  if (!vt) return false;
  // 从最后一个 output 标记到屏底
  int32_t start = -1;
  for (uint32_t y = 0; y < vt->rows; y++) if (vt->screen[y].mark) start = (int32_t)y;
  if (start < 0) start = 0;
  vt->sel.start_row = vt->sb_len + (uint32_t)start; vt->sel.start_col = 0;
  vt->sel.end_row = vt->sb_len + vt->rows - 1; vt->sel.end_col = vt->cols - 1;
  vt->has_sel = true;
  return true;
}
void appine_vt_select_clear(AppineVt *vt) { if (vt) vt->has_sel = false; }

// 从绝对行取一行文本（含选区裁剪）
static void row_text(AppineVt *vt, uint32_t abs, bool trim_right, uint8_t **out, size_t *olen) {
  uint8_t *b = NULL; size_t l = 0, c = 0;
  const Cell *cells;
  SbRow *sr = NULL;
  uint32_t ncols = vt->cols;
  if (abs < vt->sb_len) { sr = &vt->sb[(vt->sb_head + abs) % vt->sb_cap]; cells = sr->cells; }
  else { uint32_t sy = abs - vt->sb_len; cells = sy < vt->rows ? vt->screen[sy].cells : NULL; }
  if (!cells) { *out = NULL; *olen = 0; return; }
  uint32_t last_nonsp = 0;
  for (uint32_t x = 0; x < ncols; x++) {
    const Cell *cl = &cells[x];
    if ((cl->attrs & ATTR_WIDTH_MASK) == (WIDTH_TAIL << 12)) continue;
    if (cl->n) last_nonsp = x + 1;
  }
  uint32_t end = trim_right && last_nonsp ? last_nonsp : ncols;
  for (uint32_t x = 0; x < end; x++) {
    const Cell *cl = &cells[x];
    if ((cl->attrs & ATTR_WIDTH_MASK) == (WIDTH_TAIL << 12)) continue;
    if (!cl->n) { buf_put(&b, &l, &c, " ", 1); continue; }
    for (int k = 0; k < cl->n; k++) {
      uint32_t cp = cl->cp[k];
      uint8_t u[4]; int un = 0;
      if (cp < 0x80) u[un++] = (uint8_t)cp;
      else if (cp < 0x800) { u[un++] = 0xC0 | (cp >> 6); u[un++] = 0x80 | (cp & 0x3f); }
      else if (cp < 0x10000) { u[un++] = 0xE0 | (cp >> 12); u[un++] = 0x80 | ((cp >> 6) & 0x3f); u[un++] = 0x80 | (cp & 0x3f); }
      else { u[un++] = 0xF0 | (cp >> 18); u[un++] = 0x80 | ((cp >> 12) & 0x3f); u[un++] = 0x80 | ((cp >> 6) & 0x3f); u[un++] = 0x80 | (cp & 0x3f); }
      buf_put(&b, &l, &c, u, (size_t)un);
    }
  }
  if (trim_right) { /* 已裁 */ }
  buf_put(&b, &l, &c, "\n", 1);
  *out = b; *olen = l;
}

const uint8_t *appine_vt_copy(AppineVt *vt, size_t *len) {
  static uint8_t *copy_buf = NULL;
  if (!vt) { *len = 0; return NULL; }
  free(copy_buf); copy_buf = NULL;
  if (!vt->has_sel) { *len = 0; return NULL; }
  uint8_t *b = NULL; size_t l = 0, c = 0;
  uint32_t r0 = vt->sel.start_row < vt->sel.end_row ? vt->sel.start_row : vt->sel.end_row;
  uint32_t r1 = vt->sel.start_row > vt->sel.end_row ? vt->sel.start_row : vt->sel.end_row;
  if (r1 >= vt->sb_len + vt->rows) r1 = vt->sb_len + vt->rows - 1;
  if (!vt->sel.rect) {
    // 线性：逐行取（端点裁剪列简化为整行）
    for (uint32_t r = r0; r <= r1; r++) {
      uint8_t *rb; size_t rl;
      row_text(vt, r, true, &rb, &rl);
      if (rb) buf_put(&b, &l, &c, rb, rl);
      free(rb);
    }
  } else {
    uint32_t c0 = vt->sel.start_col < vt->sel.end_col ? vt->sel.start_col : vt->sel.end_col;
    uint32_t c1 = vt->sel.start_col > vt->sel.end_col ? vt->sel.start_col : vt->sel.end_col;
    for (uint32_t r = r0; r <= r1; r++) {
      const Cell *cells; SbRow *sr = NULL;
      if (r < vt->sb_len) { sr = &vt->sb[(vt->sb_head + r) % vt->sb_cap]; cells = sr->cells; }
      else { uint32_t sy = r - vt->sb_len; cells = sy < vt->rows ? vt->screen[sy].cells : NULL; }
      if (!cells) continue;
      for (uint32_t x = c0; x <= c1 && x < vt->cols; x++) {
        const Cell *cl = &cells[x];
        if ((cl->attrs & ATTR_WIDTH_MASK) == (WIDTH_TAIL << 12)) continue;
        if (!cl->n) { buf_put(&b, &l, &c, " ", 1); continue; }
        for (int k = 0; k < cl->n; k++) {
          uint32_t cp = cl->cp[k];
          uint8_t u[4]; int un = 0;
          if (cp < 0x80) u[un++] = (uint8_t)cp;
          else if (cp < 0x800) { u[un++] = 0xC0 | (cp >> 6); u[un++] = 0x80 | (cp & 0x3f); }
          else if (cp < 0x10000) { u[un++] = 0xE0 | (cp >> 12); u[un++] = 0x80 | ((cp >> 6) & 0x3f); u[un++] = 0x80 | (cp & 0x3f); }
          else { u[un++] = 0xF0 | (cp >> 18); u[un++] = 0x80 | ((cp >> 12) & 0x3f); u[un++] = 0x80 | ((cp >> 6) & 0x3f); u[un++] = 0x80 | (cp & 0x3f); }
          buf_put(&b, &l, &c, u, (size_t)un);
        }
      }
      if (r < r1) buf_put(&b, &l, &c, "\n", 1);
    }
  }
  copy_buf = b; *len = l;
  return b;
}

const uint8_t *appine_vt_link(AppineVt *vt, uint16_t x, uint16_t y, size_t *len) {
  if (!vt) { *len = 0; return NULL; }
  static uint16_t last_link = 0;
  uint32_t abs = vt->viewport + y;
  const Cell *cells = NULL;
  if (abs < vt->sb_len) cells = vt->sb[(vt->sb_head + abs) % vt->sb_cap].cells;
  else if (abs - vt->sb_len < vt->rows) cells = vt->screen[abs - vt->sb_len].cells;
  if (!cells || x >= vt->cols || !cells[x].link) { *len = 0; last_link = 0; return NULL; }
  uint16_t lid = cells[x].link;
  if (lid == last_link) { *len = strlen(vt->links[lid - 1]); return (const uint8_t *)vt->links[lid - 1]; }
  last_link = lid;
  *len = strlen(vt->links[lid - 1]);
  return (const uint8_t *)vt->links[lid - 1];
}

bool appine_vt_prompt_click(AppineVt *vt, uint16_t x, uint16_t y) {
  if (!vt) return false;
  (void)x;
  if (y < vt->rows && vt->screen[y].mark == 1) {
    // 点击提示符行 → 跳回底部（简化）
    vt->viewport = vt->sb_len;
    return true;
  }
  return false;
}

// ---- 搜索 ----

static void search_recompute(AppineVt *vt) {
  free(vt->sr.rows);
  vt->sr.rows = NULL; vt->sr.rows_len = 0; vt->sr.rows_cap = 0; vt->sr.selected = -1;
  if (!vt->sr.active || !vt->sr.needle) return;
  size_t total = vt->sb_len + vt->rows;
  for (uint32_t r = 0; r < total; r++) {
    const Cell *cells; SbRow *sr = NULL;
    if (r < vt->sb_len) { sr = &vt->sb[(vt->sb_head + r) % vt->sb_cap]; cells = sr->cells; }
    else { uint32_t sy = r - vt->sb_len; cells = sy < vt->rows ? vt->screen[sy].cells : NULL; }
    if (!cells) continue;
    // 行文本
    char *line = malloc(vt->cols * 4 + 1); size_t ln = 0;
    for (uint32_t x = 0; x < vt->cols; x++) {
      const Cell *cl = &cells[x];
      if ((cl->attrs & ATTR_WIDTH_MASK) == (WIDTH_TAIL << 12)) continue;
      uint32_t cp = cl->n ? cl->cp[0] : ' ';
      if (cp < 0x80) line[ln++] = (char)cp;
      else if (cp < 0x800) { line[ln++] = (char)(0xC0 | (cp >> 6)); line[ln++] = (char)(0x80 | (cp & 0x3f)); }
      else if (cp < 0x10000) { line[ln++] = (char)(0xE0 | (cp >> 12)); line[ln++] = (char)(0x80 | ((cp >> 6) & 0x3f)); line[ln++] = (char)(0x80 | (cp & 0x3f)); }
      else { line[ln++] = (char)(0xF0 | (cp >> 18)); line[ln++] = (char)(0x80 | ((cp >> 12) & 0x3f)); line[ln++] = (char)(0x80 | ((cp >> 6) & 0x3f)); line[ln++] = (char)(0x80 | (cp & 0x3f)); }
    }
    line[ln] = 0;
    if (ln >= vt->sr.needle_len && memmem(line, ln, vt->sr.needle, vt->sr.needle_len)) {
      if (vt->sr.rows_len == vt->sr.rows_cap) {
        vt->sr.rows_cap = vt->sr.rows_cap ? vt->sr.rows_cap * 2 : 16;
        vt->sr.rows = xrealloc(vt->sr.rows, vt->sr.rows_cap * sizeof(uint32_t));
      }
      vt->sr.rows[vt->sr.rows_len++] = r;
    }
    free(line);
  }
  if (vt->sr.rows_len) vt->sr.selected = (int64_t)(vt->sr.rows_len - 1); // 最新
}

bool appine_vt_search(AppineVt *vt, const uint8_t *needle, size_t len) {
  if (!vt) return false;
  free(vt->sr.needle);
  if (!needle || !len) { vt->sr.active = false; vt->sr.needle = NULL; return false; }
  vt->sr.needle = malloc(len); memcpy(vt->sr.needle, needle, len);
  vt->sr.needle_len = len; vt->sr.active = true;
  search_recompute(vt);
  return vt->sr.rows_len > 0;
}

bool appine_vt_search_select(AppineVt *vt, bool older) {
  if (!vt || !vt->sr.active || !vt->sr.rows_len) return false;
  int64_t t = vt->sr.selected + (older ? -1 : 1);
  if (t < 0) t = 0;
  if (t >= (int64_t)vt->sr.rows_len) t = (int64_t)vt->sr.rows_len - 1;
  vt->sr.selected = t;
  // 跳到该行
  uint32_t abs = vt->sr.rows[(size_t)t];
  if (abs < vt->sb_len) vt->viewport = abs;
  else vt->viewport = vt->sb_len;
  return true;
}

const uint32_t *appine_vt_search_rows(AppineVt *vt, size_t *len, int64_t *selected) {
  if (!vt) { *len = 0; *selected = -1; return NULL; }
  *len = vt->sr.rows_len;
  *selected = vt->sr.selected;
  return vt->sr.rows;
}

void appine_vt_search_end(AppineVt *vt) {
  if (!vt) return;
  vt->sr.active = false;
  free(vt->sr.needle); vt->sr.needle = NULL;
  free(vt->sr.rows); vt->sr.rows = NULL; vt->sr.rows_len = 0;
  vt->sr.selected = -1;
}

int32_t appine_vt_clear(AppineVt *vt) {
  if (!vt) return -1;
  // 清屏 + 清历史，保留当前行提示符
  for (size_t i = 0; i < vt->sb_len; i++) free(vt->sb[(vt->sb_head + i) % vt->sb_cap].cells);
  vt->sb_len = 0; vt->sb_head = 0; vt->viewport = 0;
  for (uint32_t y = 0; y < vt->rows; y++) { clear_row(&vt->screen[y], vt->cols, 0, vt->cols - 1); vt->screen[y].mark = 0; }
  vt->cx = 0; vt->cy = 0;
  vt->has_sel = false;
  return 0;
}

bool appine_vt_reset(AppineVt *vt, uint64_t *clipboard_generation) {
  if (!vt) return false;
  bool had_prompt = appine_vt_at_prompt(vt);
  // RIS
  for (uint32_t y = 0; y < vt->rows; y++) { clear_row(&vt->screen[y], vt->cols, 0, vt->cols - 1); vt->screen[y].wrap = 0; vt->screen[y].mark = 0; }
  vt->cx = 0; vt->cy = 0; vt->cur_attrs = 0; vt->cur_fg = 0; vt->cur_bg = 0;
  vt->scroll_top = 0; vt->scroll_bot = (uint16_t)(vt->rows - 1);
  vt->app_cursor = vt->mouse_any = vt->mouse_press = vt->mouse_motion = vt->mouse_sgr = false;
  vt->bracket_paste = vt->focus_events = vt->alt = vt->alt_scroll = vt->sync_output = false;
  vt->has_sel = false;
  vt->ef.clipboard_reset = true; vt->ef.clipboard_generation++;
  *clipboard_generation = vt->ef.clipboard_generation;
  return had_prompt;
}

bool appine_vt_take_title_changed(AppineVt *vt) {
  if (!vt) return false;
  bool t = vt->title_changed;
  vt->title_changed = false;
  return t;
}

void appine_vt_take_effects(AppineVt *vt, AppineVtEffects *out) {
  if (!vt || !out) return;
  memset(out, 0, sizeof(*out));
  out->bells = vt->ef.bells;
  out->clipboard = vt->ef.clipboard;
  out->clip = vt->ef.clip; out->clip_len = vt->ef.clip_len;
  out->notified = vt->ef.notified;
  out->title = vt->ef.title; out->title_len = vt->ef.title_len;
  out->body = vt->ef.body; out->body_len = vt->ef.body_len;
  out->progress_state = vt->ef.progress_state;
  out->progress = vt->ef.progress;
  out->statuses = vt->ef.statuses; out->statuses_len = vt->ef.statuses_len;
  out->clipboard_reads = vt->ef.clipboard_reads;
  out->clipboard_read_kind = vt->ef.clipboard_read_kind;
  out->clipboard_reset = vt->ef.clipboard_reset;
  out->clipboard_generation = vt->ef.clipboard_generation;
  out->command_finished = vt->ef.command_finished;
  out->command_has_exit = vt->ef.command_has_exit;
  out->command_exit = vt->ef.command_exit;
  out->command_ms = vt->ef.command_ms;
  out->tmux_detached = vt->ef.tmux_detached;
  // 取走即清
  vt->ef.bells = 0;
  vt->ef.clipboard = APPINE_CLIPBOARD_NONE;
  vt->ef.notified = false;
  vt->ef.progress_state = -1; vt->ef.progress = -1;
  vt->ef.statuses = NULL; vt->ef.statuses_len = 0;
  vt->ef.clipboard_reset = false;
  vt->ef.clipboard_reads = 0;
  vt->ef.command_finished = false;
}

const uint8_t *appine_vt_title(AppineVt *vt, size_t *len) {
  if (!vt) { *len = 0; return NULL; }
  *len = vt->title_len;
  return vt->title;
}

bool appine_vt_message(AppineVt *vt, const uint8_t *text, size_t len) {
  if (!vt) return false;
  appine_vt_feed(vt, text, len, false);
  return true;
}

const uint8_t *appine_vt_transcript(AppineVt *vt, size_t *len) {
  static uint8_t *tr = NULL;
  if (!vt) { *len = 0; return NULL; }
  free(tr); tr = NULL;
  uint8_t *b = NULL; size_t l = 0, c = 0;
  for (uint32_t r = 0; r < vt->sb_len + vt->rows; r++) {
    uint8_t *rb; size_t rl;
    row_text(vt, r, true, &rb, &rl);
    if (rb) buf_put(&b, &l, &c, rb, rl);
    free(rb);
  }
  tr = b; *len = l;
  return tr;
}

// ---- 快照（自洽格式）----
// magic "VLVT1" + u32 cols + u32 rows + u64 sb_len + cursor + fg/bg + 每 sb 行 cells + 每 screen 行

int32_t appine_vt_snapshot(AppineVt *vt, uint8_t **out, size_t *len, uint64_t *seq) {
  static uint8_t *snap = NULL;
  if (!vt || !out || !len) return -1;
  free(snap); snap = NULL;
  uint8_t *b = NULL; size_t l = 0, c = 0;
  buf_put(&b, &l, &c, "VLVT1", 5);
  uint8_t t8[16];
  le32(t8, vt->cols); buf_put(&b, &l, &c, t8, 4);
  le32(t8, vt->rows); buf_put(&b, &l, &c, t8, 4);
  le64(t8, vt->sb_len); buf_put(&b, &l, &c, t8, 8);
  le32(t8, vt->cx); buf_put(&b, &l, &c, t8, 4);
  le32(t8, vt->cy); buf_put(&b, &l, &c, t8, 4);
  le32(t8, vt->fg_default); buf_put(&b, &l, &c, t8, 4);
  le32(t8, vt->bg_default); buf_put(&b, &l, &c, t8, 4);
  uint8_t f = (uint8_t)(vt->light ? 1 : 0); buf_put(&b, &l, &c, &f, 1);
  for (size_t i = 0; i < vt->sb_len; i++) {
    SbRow *sr = &vt->sb[(vt->sb_head + i) % vt->sb_cap];
    uint8_t m = (uint8_t)(sr->mark | (sr->wrap << 1));
    buf_put(&b, &l, &c, &m, 1);
    buf_put(&b, &l, &c, sr->cells, vt->cols * sizeof(Cell));
  }
  for (uint32_t y = 0; y < vt->rows; y++) {
    uint8_t m = (uint8_t)(vt->screen[y].mark | (vt->screen[y].wrap << 1));
    buf_put(&b, &l, &c, &m, 1);
    buf_put(&b, &l, &c, vt->screen[y].cells, vt->cols * sizeof(Cell));
  }
  snap = b; *out = b; *len = l;
  vt->snap_seq++;
  vt->snap_pending = true;
  *seq = vt->snap_seq;
  return 1;
}

void appine_vt_snapshot_committed(AppineVt *vt, uint64_t seq) {
  if (vt && seq == vt->snap_seq) vt->snap_pending = false;
}

void appine_vt_free_snapshot(uint8_t *data, size_t len) { (void)len; free(data); }

AppineVt *appine_vt_restore(const uint8_t *data, size_t len, uint16_t cols, uint16_t rows,
                            uint32_t cell_width, uint32_t cell_height) {
  if (!data || len < 5 + 4 + 4 + 8 + 4 + 4 + 4 + 4 + 1 || memcmp(data, "VLVT1", 5) != 0) return NULL;
  AppineVt *vt = appine_vt_new(cols, rows, cell_width, cell_height);
  if (!vt) return NULL;
  size_t o = 5;
  uint32_t sc = le32rd(data + o); o += 4;
  uint32_t srr = le32rd(data + o); o += 4;
  (void)sc; (void)srr;
  uint64_t sbl = le64rd(data + o); o += 8;
  vt->cx = le32rd(data + o); o += 4;
  vt->cy = le32rd(data + o); o += 4;
  vt->fg_default = le32rd(data + o); o += 4;
  vt->bg_default = le32rd(data + o); o += 4;
  vt->light = data[o++] != 0;
  if (vt->cx >= vt->cols) vt->cx = vt->cols - 1;
  if (vt->cy >= vt->rows) vt->cy = vt->rows - 1;
  // 历史行
  size_t cellbytes = vt->cols * sizeof(Cell);
  for (uint64_t i = 0; i < sbl && o + 1 + cellbytes <= len; i++) {
    uint8_t m = data[o++];
    if (vt->sb_cap == 0) { vt->sb_cap = 256; vt->sb = xrealloc(vt->sb, vt->sb_cap * sizeof(SbRow)); }
    if (vt->sb_len == vt->sb_cap) {
      // 截断：丢最旧
      free(vt->sb[vt->sb_head].cells);
      vt->sb_head = (vt->sb_head + 1) % vt->sb_cap;
      vt->sb_len--;
    }
    SbRow *sr = &vt->sb[(vt->sb_head + vt->sb_len) % vt->sb_cap];
    sr->cells = malloc(cellbytes);
    memcpy(sr->cells, data + o, cellbytes);
    sr->mark = m & 3; sr->wrap = (m >> 1) & 1;
    vt->sb_len++;
    o += cellbytes;
  }
  for (uint32_t y = 0; y < vt->rows && o + 1 + cellbytes <= len; y++) {
    uint8_t m = data[o++];
    memcpy(vt->screen[y].cells, data + o, cellbytes);
    vt->screen[y].mark = m & 3; vt->screen[y].wrap = (m >> 1) & 1;
    o += cellbytes;
  }
  vt->viewport = vt->sb_len;
  return vt;
}

const uint8_t *appine_vt_version(size_t *len) {
  static const char *V = "vela-minimal-vt/0.9.25 (no libghostty)";
  *len = strlen(V);
  return (const uint8_t *)V;
}

bool appine_vt_compress_wanted(AppineVt *vt) { (void)vt; return false; }
int32_t appine_vt_compress_step(AppineVt *vt, bool may_wait) { (void)vt; (void)may_wait; return APPINE_COMPRESS_DONE; }
void appine_vt_compress_all(AppineVt *vt) { (void)vt; }
void appine_vt_drop_images(AppineVt *vt) { (void)vt; }
