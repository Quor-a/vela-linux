// VelaTerminal: JNI glue between VtNative.kt (Appine's Kotlin VT UI stack) and vt.c
// (libghostty-vt terminal), adapted from appine's vt.rs. Differences from appine:
//  - no appine kernel: process output is fed in from Java via VtNative.feed(), the pump drains an
//    internal queue; replies go back through VtSession.write([B).
//  - no foreground-process fallback titles / password detection / foreground-reporter tracking:
//    titles come from OSC 0/2 only, busy falls back to prompt marks + recent activity.
//  - snapshot/restore, scrollback compression, images, selection, search all kept.

#include <jni.h>
#include <pthread.h>
#include <stdatomic.h>
#include <stdbool.h>
#include <stddef.h>
#include <stdint.h>
#include <stdlib.h>
#include <string.h>
#include <time.h>
#include <android/bitmap.h>

// ---- vt.c ABI (hosts/android/src/vt.c) ----

typedef struct { uint8_t _opaque[0]; } AppineVt;
typedef struct { uint8_t _opaque[0]; } AppineVtRender;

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

extern AppineVt *appine_vt_new(uint16_t cols, uint16_t rows, uint32_t cell_width, uint32_t cell_height);
extern AppineVt *appine_vt_restore(const uint8_t *data, size_t len, uint16_t cols, uint16_t rows,
                                   uint32_t cell_width, uint32_t cell_height);
extern void appine_vt_set_cursor(AppineVt *vt, int32_t style, bool blink);
extern void appine_vt_set_theme(AppineVt *vt, bool light);
extern void appine_vt_free(AppineVt *vt);
extern void appine_vt_feed(AppineVt *vt, const uint8_t *data, size_t len, bool background);
extern const uint8_t *appine_vt_take_replies(AppineVt *vt, size_t *len);
extern void appine_vt_set_password_input(AppineVt *vt, bool on);
extern void appine_vt_resize(AppineVt *vt, uint16_t cols, uint16_t rows, uint32_t cell_width, uint32_t cell_height);
extern void appine_vt_scroll(AppineVt *vt, int32_t delta);
extern bool appine_vt_at_prompt(AppineVt *vt);
extern bool appine_vt_is_alternate(AppineVt *vt);
extern int32_t appine_vt_prompt_mode(AppineVt *vt);
extern void appine_vt_jump_prompt(AppineVt *vt, int32_t delta);
extern AppineVtRender *appine_vt_render_new(void);
extern void appine_vt_render_free(AppineVtRender *render);
extern bool appine_vt_frame_begin(AppineVt *vt, AppineVtRender *render, bool full);
extern const uint8_t *appine_vt_frame_end(AppineVtRender *render, size_t *len);
extern bool appine_vt_image(AppineVt *vt, uint32_t id, uint64_t generation, uint8_t *out,
                            uint32_t width, uint32_t height, size_t stride);
extern ptrdiff_t appine_vt_key(AppineVt *vt, int32_t key, uint16_t mods, uint16_t consumed,
                               int32_t action, const uint8_t *text, size_t text_len, uint32_t unshifted,
                               uint8_t *out, size_t cap);
extern int32_t appine_vt_paste(AppineVt *vt, const uint8_t *data, size_t len, bool allow_unsafe);
extern ptrdiff_t appine_vt_mouse(AppineVt *vt, int32_t action, int32_t button, uint16_t mods,
                                 float x, float y, bool pressed, uint8_t *out, size_t cap);
extern bool appine_vt_mouse_shift_capture(AppineVt *vt);
extern ptrdiff_t appine_vt_focus(AppineVt *vt, bool gained, uint8_t *out, size_t cap);
extern bool appine_vt_gesture_press(AppineVt *vt, int32_t behavior, uint16_t x, uint16_t y, double px, double py);
extern bool appine_vt_gesture_drag(AppineVt *vt, uint16_t x, uint16_t y, double px, double py);
extern void appine_vt_gesture_end(AppineVt *vt);
extern int32_t appine_vt_mouse_press(AppineVt *vt, uint16_t x, uint16_t y, double px, double py,
                                     uint64_t time_ns, uint64_t interval_ns, bool output);
extern int32_t appine_vt_mouse_drag(AppineVt *vt, uint16_t x, uint16_t y, double px, double py, bool rectangle);
extern int32_t appine_vt_mouse_release(AppineVt *vt, int32_t x, int32_t y);
extern bool appine_vt_select_context(AppineVt *vt, uint16_t x, uint16_t y);
extern bool appine_vt_select_grab(AppineVt *vt, bool end);
extern bool appine_vt_select_to(AppineVt *vt, uint16_t x, uint16_t y);
extern bool appine_vt_select_adjust(AppineVt *vt, int32_t adjustment);
extern bool appine_vt_select_rectangle(AppineVt *vt, bool on);
extern bool appine_vt_select_all(AppineVt *vt);
extern bool appine_vt_output_at(AppineVt *vt, uint16_t x, uint16_t y);
extern bool appine_vt_select_output(AppineVt *vt);
extern void appine_vt_select_clear(AppineVt *vt);
extern const uint8_t *appine_vt_copy(AppineVt *vt, size_t *len);
extern const uint8_t *appine_vt_link(AppineVt *vt, uint16_t x, uint16_t y, size_t *len);
extern bool appine_vt_prompt_click(AppineVt *vt, uint16_t x, uint16_t y);
extern bool appine_vt_search(AppineVt *vt, const uint8_t *needle, size_t len);
extern bool appine_vt_search_select(AppineVt *vt, bool older);
extern const uint32_t *appine_vt_search_rows(AppineVt *vt, size_t *len, int64_t *selected);
extern void appine_vt_search_end(AppineVt *vt);
extern int32_t appine_vt_clear(AppineVt *vt);
extern bool appine_vt_reset(AppineVt *vt, uint64_t *clipboard_generation);
extern bool appine_vt_take_title_changed(AppineVt *vt);
extern void appine_vt_take_effects(AppineVt *vt, AppineVtEffects *out);
extern const uint8_t *appine_vt_title(AppineVt *vt, size_t *len);
extern bool appine_vt_message(AppineVt *vt, const uint8_t *text, size_t len);
extern const uint8_t *appine_vt_transcript(AppineVt *vt, size_t *len);
extern int32_t appine_vt_snapshot(AppineVt *vt, uint8_t **out, size_t *len, uint64_t *seq);
extern void appine_vt_snapshot_committed(AppineVt *vt, uint64_t seq);
extern void appine_vt_free_snapshot(uint8_t *data, size_t len);
extern const uint8_t *appine_vt_version(size_t *len);
extern bool appine_vt_compress_wanted(AppineVt *vt);
extern int32_t appine_vt_compress_step(AppineVt *vt, bool may_wait);
extern void appine_vt_compress_all(AppineVt *vt);
extern void appine_vt_drop_images(AppineVt *vt);

// ---- helpers ----

static int64_t mono_ms(void) {
  static _Atomic int64_t start = 0;
  int64_t s = atomic_load(&start);
  if (s == 0) {
    struct timespec ts;
    clock_gettime(CLOCK_MONOTONIC, &ts);
    s = ts.tv_sec * 1000 + ts.tv_nsec / 1000000;
    int64_t expect = 0;
    atomic_compare_exchange_strong(&start, &expect, s);
  }
  struct timespec ts;
  clock_gettime(CLOCK_MONOTONIC, &ts);
  int64_t now = ts.tv_sec * 1000 + ts.tv_nsec / 1000000;
  return (now - s) + 1; // >= 1, 0 means "never"
}

static JavaVM *VM = NULL;
static jclass SESSION_CLASS = NULL; // unused
static jmethodID THROW_NEW = NULL;

__attribute__((constructor))
static void vela_jni_ctor(void) { /* nothing */ }

JNIEXPORT jint JNI_OnLoad(JavaVM *vm, void *reserved) {
  (void)reserved;
  VM = vm;
  return JNI_VERSION_1_6;
}

static void throw_ise(JNIEnv *env, const char *msg) {
  if ((*env)->ExceptionCheck(env)) return;
  jclass c = (*env)->FindClass(env, "java/lang/IllegalStateException");
  if (c) (*env)->ThrowNew(env, c, msg);
}

static jstring new_string_lossy(JNIEnv *env, const uint8_t *p, size_t len) {
  if (!p || len == 0) return NULL;
  // Modified-UTF8 tolerant: JNI NewStringUTF expects modified UTF-8; pass through, garbage in
  // is unlikely to crash. For 4-byte UTF-8 (emoji), convert to surrogate pairs.
  // Simple approach: copy with 4-byte -> surrogate pair expansion.
  size_t cap = len * 3 + 1;
  char *buf = malloc(cap);
  if (!buf) return NULL;
  size_t o = 0;
  for (size_t i = 0; i < len;) {
    uint8_t c = p[i];
    if (c < 0x80) { buf[o++] = (char)c; i++; }
    else if ((c & 0xE0) == 0xC0 && i + 1 < len) { buf[o++] = (char)c; buf[o++] = (char)p[i+1]; i += 2; }
    else if ((c & 0xF0) == 0xE0 && i + 2 < len) {
      buf[o++] = (char)c; buf[o++] = (char)p[i+1]; buf[o++] = (char)p[i+2]; i += 3;
    } else if ((c & 0xF8) == 0xF0 && i + 3 < len) {
      uint32_t cp = ((uint32_t)(c & 0x07) << 18) | ((uint32_t)(p[i+1] & 0x3F) << 12) |
                    ((uint32_t)(p[i+2] & 0x3F) << 6) | (uint32_t)(p[i+3] & 0x3F);
      cp -= 0x10000;
      uint32_t hi = 0xD800 + (cp >> 10), lo = 0xDC00 + (cp & 0x3FF);
      buf[o++] = (char)(0xE0 | (hi >> 12));
      buf[o++] = (char)(0x80 | ((hi >> 6) & 0x3F));
      buf[o++] = (char)(0x80 | (hi & 0x3F));
      buf[o++] = (char)(0xE0 | (lo >> 12));
      buf[o++] = (char)(0x80 | ((lo >> 6) & 0x3F));
      buf[o++] = (char)(0x80 | (lo & 0x3F));
      i += 4;
    } else { buf[o++] = '?'; i++; }
  }
  buf[o] = 0;
  jstring s = (*env)->NewStringUTF(env, buf);
  free(buf);
  return s;
}

static jbyteArray bytes_array(JNIEnv *env, const uint8_t *p, size_t len) {
  if (!p || len == 0) return (*env)->NewByteArray(env, 0);
  jbyteArray a = (*env)->NewByteArray(env, (jsize)len);
  if (!a) return NULL;
  (*env)->SetByteArrayRegion(env, a, 0, (jsize)len, (const jbyte *)p);
  return a;
}

// ---- Tab ----

typedef struct {
  jlong id;
  pthread_mutex_t term;
  pthread_mutex_t render;
  AppineVt *vt;
  AppineVtRender *rnd;
  atomic_bool dirty;
  atomic_bool frame_dirty;
  atomic_bool frame_waiting;
  pthread_mutex_t gate;
  pthread_cond_t gate_cond;
  atomic_bool alive;         // tab not destroyed
  atomic_ullong last_output_ms;
  // pump input queue
  pthread_mutex_t q;
  pthread_cond_t q_cond;
  uint8_t *in;
  size_t in_len, in_cap;
  bool eof;
  bool pumping;
} Tab;

#define MAX_TABS 32
static Tab *TABS[MAX_TABS];
static pthread_mutex_t TABS_L = PTHREAD_MUTEX_INITIALIZER;
static _Atomic jlong NEXT_TAB = 1;

static Tab *tab_get(jlong h) {
  pthread_mutex_lock(&TABS_L);
  Tab *t = NULL;
  for (int i = 0; i < MAX_TABS; i++) if (TABS[i] && TABS[i]->id == h) { t = TABS[i]; break; }
  pthread_mutex_unlock(&TABS_L);
  return (t && atomic_load(&t->alive)) ? t : NULL;
}

static void tab_remove(jlong h) {
  pthread_mutex_lock(&TABS_L);
  for (int i = 0; i < MAX_TABS; i++) if (TABS[i] && TABS[i]->id == h) { TABS[i] = NULL; break; }
  pthread_mutex_unlock(&TABS_L);
}

static void mark_frame_dirty(Tab *t) { atomic_store(&t->frame_dirty, true); }

static void frame_wait_enter(Tab *t) { atomic_store(&t->frame_waiting, true); }

static void frame_wait_exit(Tab *t) {
  atomic_store(&t->frame_waiting, false);
  pthread_mutex_lock(&t->gate);
  pthread_cond_broadcast(&t->gate_cond);
  pthread_mutex_unlock(&t->gate);
}

static void yield_for_frame(Tab *t) {
  if (!atomic_load(&t->frame_waiting)) return;
  pthread_mutex_lock(&t->gate);
  struct timespec ts;
  for (int i = 0; i < 8 && atomic_load(&t->frame_waiting); i++) {
    clock_gettime(CLOCK_REALTIME, &ts);
    ts.tv_nsec += 1000000; // 1ms
    if (ts.tv_nsec >= 1000000000L) { ts.tv_sec++; ts.tv_nsec -= 1000000000L; }
    pthread_cond_timedwait(&t->gate_cond, &t->gate, &ts);
  }
  pthread_mutex_unlock(&t->gate);
}

// queue: append bytes (called from Java threads)
static void queue_push(Tab *t, const uint8_t *data, size_t len) {
  pthread_mutex_lock(&t->q);
  if (t->in_len + len > t->in_cap) {
    size_t cap = t->in_cap ? t->in_cap : 65536;
    while (cap < t->in_len + len) cap *= 2;
    uint8_t *n = realloc(t->in, cap);
    if (n) { t->in = n; t->in_cap = cap; }
  }
  if (t->in_len + len <= t->in_cap) {
    memcpy(t->in + t->in_len, data, len);
    t->in_len += len;
  }
  pthread_cond_signal(&t->q_cond);
  pthread_mutex_unlock(&t->q);
}

// queue: take a run of bytes (up to max), 0 if empty; blocks up to timeout_ms unless no_wait
static size_t queue_take(Tab *t, uint8_t *out, size_t max, int timeout_ms, bool no_wait, bool *timed) {
  pthread_mutex_lock(&t->q);
  if (t->in_len == 0 && !no_wait && !t->eof) {
    struct timespec ts;
    clock_gettime(CLOCK_REALTIME, &ts);
    ts.tv_nsec += (long)timeout_ms * 1000000L;
    ts.tv_sec += ts.tv_nsec / 1000000000L;
    ts.tv_nsec %= 1000000000L;
    pthread_cond_timedwait(&t->q_cond, &t->q, &ts);
  }
  size_t n = t->in_len < max ? t->in_len : max;
  if (n) { memcpy(out, t->in, n); memmove(t->in, t->in + n, t->in_len - n); t->in_len -= n; }
  if (timed) *timed = (t->in_len == 0);
  pthread_mutex_unlock(&t->q);
  return n;
}

static void queue_signal(Tab *t) {
  pthread_mutex_lock(&t->q);
  pthread_cond_signal(&t->q_cond);
  pthread_mutex_unlock(&t->q);
}

// ---- effects delivery ----

typedef struct {
  char *id, *title, *message;
  int32_t state, kind, progress;
} StatusR;

static size_t decode_statuses(const uint8_t *b, size_t len, StatusR **out) {
  StatusR *rs = NULL;
  size_t n = 0, cap = 0;
  size_t off = 0;
  while (len >= off + STATUS_HEADER_BYTES) {
    const uint8_t *h = b + off;
    size_t id = h[3], title = h[4], message = ((size_t)h[5] << 8) | h[6];
    size_t end = off + STATUS_HEADER_BYTES + id + title + message;
    if (end > len) break;
    if (n == cap) { cap = cap ? cap * 2 : 4; rs = realloc(rs, cap * sizeof(StatusR)); }
    StatusR *r = &rs[n++];
    r->state = h[0];
    r->kind = h[1];
    r->progress = (int32_t)(int8_t)h[2];
    r->id = malloc(id + 1); memcpy(r->id, h + STATUS_HEADER_BYTES, id); r->id[id] = 0;
    r->title = malloc(title + 1); memcpy(r->title, h + STATUS_HEADER_BYTES + id, title); r->title[title] = 0;
    r->message = malloc(message + 1); memcpy(r->message, h + STATUS_HEADER_BYTES + id + title, message); r->message[message] = 0;
    off = end;
  }
  *out = rs;
  return n;
}

static bool call_void(JNIEnv *env, jobject o, const char *name, const char *sig, ...) {
  va_list ap;
  va_start(ap, sig);
  jclass c = (*env)->GetObjectClass(env, o);
  jmethodID m = (*env)->GetMethodID(env, c, name, sig);
  (*env)->DeleteLocalRef(env, c);
  if (!m) { va_end(ap); return false; }
  jvalue args[8];
  // Fill from va_list per JNI types: use CallVoidMethodV
  (*env)->CallVoidMethodV(env, o, m, ap);
  va_end(ap);
  if ((*env)->ExceptionCheck(env)) { (*env)->ExceptionClear(env); return false; }
  return true;
}

static bool call_write_bytes(JNIEnv *env, jobject o, jbyteArray a) {
  jclass c = (*env)->GetObjectClass(env, o);
  jmethodID m = (*env)->GetMethodID(env, c, "write", "([B)V");
  (*env)->DeleteLocalRef(env, c);
  if (!m) return false;
  (*env)->CallVoidMethod(env, o, m, a);
  if ((*env)->ExceptionCheck(env)) { (*env)->ExceptionClear(env); return false; }
  return true;
}

static void free_effects_payload(AppineVtEffects *e) {
  // vt.c keeps payloads until the next feed; we copy strings before use, nothing to free here
  (void)e;
}

// ---- prompt / busy ----

static bool busy_state(Tab *t) {
  pthread_mutex_lock(&t->term);
  bool at = appine_vt_at_prompt(t->vt);
  bool alt = appine_vt_is_alternate(t->vt);
  int32_t mode = appine_vt_prompt_mode(t->vt);
  pthread_mutex_unlock(&t->term);
  if (at) return false;
  if (alt || mode == APPINE_PROMPT_FULL) return true;
  int64_t last = (int64_t)atomic_load(&t->last_output_ms);
  int64_t now = mono_ms();
  return last != 0 && now - last <= 10000;
}

// ---- JNI implementation ----

static Tab *tab_new(jlong id) {
  Tab *t = calloc(1, sizeof(Tab));
  t->id = id;
  pthread_mutex_init(&t->term, NULL);
  pthread_mutex_init(&t->render, NULL);
  pthread_mutex_init(&t->gate, NULL);
  pthread_cond_init(&t->gate_cond, NULL);
  pthread_mutex_init(&t->q, NULL);
  pthread_cond_init(&t->q_cond, NULL);
  atomic_init(&t->dirty, false);
  atomic_init(&t->frame_dirty, true);
  atomic_init(&t->frame_waiting, false);
  atomic_init(&t->alive, true);
  atomic_init(&t->last_output_ms, 0);
  return t;
}

JNIEXPORT jlong JNICALL
Java_io_github_mthli_appine_VtNative_create(JNIEnv *env, jclass cls, jlong machine, jint console,
                                            jint cols, jint rows, jint cw, jint ch) {
  (void)env; (void)cls; (void)machine; (void)console;
  uint16_t c = (uint16_t)(cols < 1 ? 1 : (cols > 0xffff ? 0xffff : cols));
  uint16_t r = (uint16_t)(rows < 1 ? 1 : (rows > 0xffff ? 0xffff : rows));
  uint32_t w = cw < 1 ? 1 : (uint32_t)cw, h = ch < 1 ? 1 : (uint32_t)ch;
  AppineVt *vt = appine_vt_new(c, r, w, h);
  if (!vt) { throw_ise(env, "cannot create a terminal"); return 0; }
  AppineVtRender *rd = appine_vt_render_new();
  if (!rd) { appine_vt_free(vt); throw_ise(env, "cannot create a terminal"); return 0; }
  pthread_mutex_lock(&TABS_L);
  jlong id = atomic_fetch_add(&NEXT_TAB, 1);
  Tab *t = tab_new(id);
  t->vt = vt;
  t->rnd = rd;
  for (int i = 0; i < MAX_TABS; i++) if (!TABS[i]) { TABS[i] = t; break; }
  pthread_mutex_unlock(&TABS_L);
  return id;
}

JNIEXPORT jlong JNICALL
Java_io_github_mthli_appine_VtNative_restore(JNIEnv *env, jclass cls, jlong machine, jint console,
                                             jbyteArray snapshot, jint cols, jint rows, jint cw, jint ch) {
  (void)cls; (void)machine; (void)console;
  jsize len = (*env)->GetArrayLength(env, snapshot);
  uint8_t *data = malloc(len > 0 ? (size_t)len : 1);
  if (!data) return 0;
  (*env)->GetByteArrayRegion(env, snapshot, 0, len, (jbyte *)data);
  uint16_t c = (uint16_t)(cols < 1 ? 1 : (cols > 0xffff ? 0xffff : cols));
  uint16_t r = (uint16_t)(rows < 1 ? 1 : (rows > 0xffff ? 0xffff : rows));
  uint32_t w = cw < 1 ? 1 : (uint32_t)cw, h = ch < 1 ? 1 : (uint32_t)ch;
  AppineVt *vt = appine_vt_restore(data, (size_t)len, c, r, w, h);
  free(data);
  if (!vt) return 0;
  AppineVtRender *rd = appine_vt_render_new();
  if (!rd) { appine_vt_free(vt); return 0; }
  pthread_mutex_lock(&TABS_L);
  jlong id = atomic_fetch_add(&NEXT_TAB, 1);
  Tab *t = tab_new(id);
  t->vt = vt;
  t->rnd = rd;
  for (int i = 0; i < MAX_TABS; i++) if (!TABS[i]) { TABS[i] = t; break; }
  pthread_mutex_unlock(&TABS_L);
  return id;
}

JNIEXPORT void JNICALL
Java_io_github_mthli_appine_VtNative_setCursor(JNIEnv *env, jclass cls, jlong h, jint style, jboolean blink) {
  (void)env; (void)cls;
  Tab *t = tab_get(h);
  if (!t) return;
  pthread_mutex_lock(&t->term);
  appine_vt_set_cursor(t->vt, style, blink != JNI_FALSE);
  pthread_mutex_unlock(&t->term);
  mark_frame_dirty(t);
}

JNIEXPORT jbyteArray JNICALL
Java_io_github_mthli_appine_VtNative_setTheme(JNIEnv *env, jclass cls, jlong h, jboolean light) {
  (void)cls;
  Tab *t = tab_get(h);
  if (!t) return NULL;
  pthread_mutex_lock(&t->term);
  appine_vt_set_theme(t->vt, light != JNI_FALSE);
  size_t len = 0;
  const uint8_t *p = appine_vt_take_replies(t->vt, &len);
  uint8_t *copy = NULL;
  if (len) { copy = malloc(len); memcpy(copy, p, len); }
  pthread_mutex_unlock(&t->term);
  mark_frame_dirty(t);
  jbyteArray a = copy ? bytes_array(env, copy, len) : (*env)->NewByteArray(env, 0);
  free(copy);
  return a;
}

JNIEXPORT void JNICALL
Java_io_github_mthli_appine_VtNative_print(JNIEnv *env, jclass cls, jlong h, jbyteArray data) {
  (void)cls;
  Tab *t = tab_get(h);
  if (!t) return;
  jsize len = (*env)->GetArrayLength(env, data);
  if (len <= 0) return;
  uint8_t buf[16384];
  uint8_t *p = buf;
  if ((size_t)len > sizeof(buf)) { p = malloc((size_t)len); if (!p) return; }
  (*env)->GetByteArrayRegion(env, data, 0, len, (jbyte *)p);
  // print() is the app's own text: feed straight into the terminal
  pthread_mutex_lock(&t->term);
  appine_vt_set_password_input(t->vt, false);
  appine_vt_feed(t->vt, p, (size_t)len, false);
  appine_vt_take_replies(t->vt, &(size_t){0}); // drop replies
  pthread_mutex_unlock(&t->term);
  mark_frame_dirty(t);
  if (p != buf) free(p);
}

// New: process output arrives here from Java (VelSession's reader side)
JNIEXPORT void JNICALL
Java_io_github_mthli_appine_VtNative_feed(JNIEnv *env, jclass cls, jlong h, jbyteArray data) {
  (void)cls;
  Tab *t = tab_get(h);
  if (!t) return;
  jsize len = (*env)->GetArrayLength(env, data);
  if (len <= 0) return;
  jbyte *p = (*env)->GetByteArrayElements(env, data, NULL);
  if (!p) return;
  queue_push(t, (const uint8_t *)p, (size_t)len);
  (*env)->ReleaseByteArrayElements(env, data, p, JNI_ABORT);
  atomic_store(&t->last_output_ms, (uint64_t)mono_ms());
}

// New: the process is gone / no more output will come
JNIEXPORT void JNICALL
Java_io_github_mthli_appine_VtNative_endOfStream(JNIEnv *env, jclass cls, jlong h) {
  (void)env; (void)cls;
  Tab *t = tab_get(h);
  if (!t) return;
  pthread_mutex_lock(&t->q);
  t->eof = true;
  pthread_cond_signal(&t->q_cond);
  pthread_mutex_unlock(&t->q);
}

JNIEXPORT void JNICALL
Java_io_github_mthli_appine_VtNative_pump(JNIEnv *env, jclass cls, jlong h, jobject session) {
  (void)cls;
  Tab *t = tab_get(h);
  if (!t) return;
  jobject g = (*env)->NewGlobalRef(env, session);
  JavaVM *vm = VM;
  JNIEnv *e = env;
  pthread_mutex_lock(&t->q);
  if (t->pumping) { pthread_mutex_unlock(&t->q); (*env)->DeleteGlobalRef(env, g); return; }
  t->pumping = true;
  pthread_mutex_unlock(&t->q);

  uint8_t buf[64 * 1024];
  bool attached = false;
  for (;;) {
    bool timed = false;
    size_t n = queue_take(t, buf, sizeof(buf), 250, false, &timed);
    if (n == 0) {
      if (t->eof) break;
      continue;
    }
    atomic_store(&t->last_output_ms, (uint64_t)mono_ms());
    // feed in chunks, yielding for a waiting frame
    size_t off = 0;
    // replies accumulate
    uint8_t *replies = NULL;
    size_t replies_len = 0, replies_cap = 0;
    bool titled = false;
    AppineVtEffects effects;
    memset(&effects, 0, sizeof(effects));
    effects.progress_state = -1;
    effects.progress = -1;
    bool have_effects = false;
    while (off < n) {
      yield_for_frame(t);
      pthread_mutex_lock(&t->term);
      size_t end = (off + 8192) < n ? (off + 8192) : n;
      appine_vt_feed(t->vt, buf + off, end - off, false);
      mark_frame_dirty(t);
      size_t rl = 0;
      const uint8_t *rp = appine_vt_take_replies(t->vt, &rl);
      if (rl) {
        if (replies_len + rl > replies_cap) {
          replies_cap = (replies_cap ? replies_cap : 256);
          while (replies_cap < replies_len + rl) replies_cap *= 2;
          uint8_t *nr = realloc(replies, replies_cap);
          if (nr) { replies = nr; } else { rl = 0; }
        }
        if (rl) { memcpy(replies + replies_len, rp, rl); replies_len += rl; }
      }
      off = end;
      if (off >= n || atomic_load(&t->frame_waiting)) {
        if (off >= n) {
          titled = appine_vt_take_title_changed(t->vt);
          appine_vt_take_effects(t->vt, &effects);
          have_effects = true;
        }
        pthread_mutex_unlock(&t->term);
        break;
      }
      pthread_mutex_unlock(&t->term);
    }
    if (replies_len) {
      jbyteArray ra = bytes_array(e, replies, replies_len);
      if (ra) call_write_bytes(e, g, ra);
      (*e)->DeleteLocalRef(e, ra);
      free(replies);
    } else free(replies);

    // dirty -> onOutput
    bool out = have_effects && !atomic_exchange(&t->dirty, false);
    if (out && !call_void(e, g, "onOutput", "()V")) break;
    if (titled && !call_void(e, g, "onTitle", "()V")) break;
    if (have_effects) {
      bool ok = true;
      if (effects.bells > 0 && !call_void(e, g, "onBell", "()V")) ok = false;
      if (ok && effects.clipboard == APPINE_CLIPBOARD_TEXT) {
        jstring s = new_string_lossy(e, effects.clip, effects.clip_len);
        jclass c = (*e)->GetObjectClass(e, g);
        jmethodID m = (*e)->GetMethodID(e, c, "onClipboard", "(Ljava/lang/String;)V");
        (*e)->DeleteLocalRef(e, c);
        if (!m) ok = false;
        else { (*e)->CallVoidMethod(e, g, m, s); if ((*e)->ExceptionCheck(e)) { (*e)->ExceptionClear(e); ok = false; } }
        if (s) (*e)->DeleteLocalRef(e, s);
      } else if (ok && effects.clipboard == APPINE_CLIPBOARD_CLEAR) {
        jclass c = (*e)->GetObjectClass(e, g);
        jmethodID m = (*e)->GetMethodID(e, c, "onClipboard", "(Ljava/lang/String;)V");
        (*e)->DeleteLocalRef(e, c);
        if (!m) ok = false;
        else { (*e)->CallVoidMethod(e, g, m, NULL); if ((*e)->ExceptionCheck(e)) { (*e)->ExceptionClear(e); ok = false; } }
      }
      if (ok && effects.notified) {
        jstring ti = new_string_lossy(e, effects.title, effects.title_len);
        jstring bo = new_string_lossy(e, effects.body, effects.body_len);
        jclass c = (*e)->GetObjectClass(e, g);
        jmethodID m = (*e)->GetMethodID(e, c, "onNotification", "(Ljava/lang/String;Ljava/lang/String;)V");
        (*e)->DeleteLocalRef(e, c);
        if (!m) ok = false;
        else { (*e)->CallVoidMethod(e, g, m, ti, bo); if ((*e)->ExceptionCheck(e)) { (*e)->ExceptionClear(e); ok = false; } }
        if (ti) (*e)->DeleteLocalRef(e, ti);
        if (bo) (*e)->DeleteLocalRef(e, bo);
      }
      if (ok && effects.progress_state >= 0) {
        jclass c = (*e)->GetObjectClass(e, g);
        jmethodID m = (*e)->GetMethodID(e, c, "onProgress", "(II)V");
        (*e)->DeleteLocalRef(e, c);
        if (!m) ok = false;
        else { (*e)->CallVoidMethod(e, g, m, effects.progress_state, effects.progress); if ((*e)->ExceptionCheck(e)) { (*e)->ExceptionClear(e); ok = false; } }
      }
      if (ok && effects.statuses_len) {
        StatusR *rs = NULL;
        size_t rn = decode_statuses(effects.statuses, effects.statuses_len, &rs);
        for (size_t i = 0; ok && i < rn; i++) {
          jstring id = new_string_lossy(e, (const uint8_t *)rs[i].id, strlen(rs[i].id));
          jstring ti = new_string_lossy(e, (const uint8_t *)rs[i].title, strlen(rs[i].title));
          jstring me = new_string_lossy(e, (const uint8_t *)rs[i].message, strlen(rs[i].message));
          jclass c = (*e)->GetObjectClass(e, g);
          jmethodID m = (*e)->GetMethodID(e, c, "onStatus", "(IIILjava/lang/String;Ljava/lang/String;Ljava/lang/String;)V");
          (*e)->DeleteLocalRef(e, c);
          if (!m) ok = false;
          else {
            (*e)->CallVoidMethod(e, g, m, rs[i].state, rs[i].kind, rs[i].progress, id, ti, me);
            if ((*e)->ExceptionCheck(e)) { (*e)->ExceptionClear(e); ok = false; }
          }
          if (id) (*e)->DeleteLocalRef(e, id);
          if (ti) (*e)->DeleteLocalRef(e, ti);
          if (me) (*e)->DeleteLocalRef(e, me);
        }
        for (size_t i = 0; i < rn; i++) { free(rs[i].id); free(rs[i].title); free(rs[i].message); }
        free(rs);
      }
      if (ok && effects.clipboard_reset) {
        jclass c = (*e)->GetObjectClass(e, g);
        jmethodID m = (*e)->GetMethodID(e, c, "onClipboardReset", "(J)V");
        (*e)->DeleteLocalRef(e, c);
        if (!m) ok = false;
        else {
          jlong gen = (jlong)(effects.clipboard_generation & 0x7fffffffffffffffULL);
          (*e)->CallVoidMethod(e, g, m, gen);
          if ((*e)->ExceptionCheck(e)) { (*e)->ExceptionClear(e); ok = false; }
        }
      }
      if (ok && effects.clipboard_reads > 0) {
        jclass c = (*e)->GetObjectClass(e, g);
        jmethodID m = (*e)->GetMethodID(e, c, "onClipboardRead", "(IIJ)V");
        (*e)->DeleteLocalRef(e, c);
        if (!m) ok = false;
        else {
          jlong gen = (jlong)(effects.clipboard_generation & 0x7fffffffffffffffULL);
          (*e)->CallVoidMethod(e, g, m, (jint)effects.clipboard_read_kind, (jint)effects.clipboard_reads, gen);
          if ((*e)->ExceptionCheck(e)) { (*e)->ExceptionClear(e); ok = false; }
        }
      }
      if (ok && effects.command_finished) {
        jclass c = (*e)->GetObjectClass(e, g);
        jmethodID m = (*e)->GetMethodID(e, c, "onCommandFinished", "(ZIJ)V");
        (*e)->DeleteLocalRef(e, c);
        if (!m) ok = false;
        else {
          (*e)->CallVoidMethod(e, g, m, effects.command_has_exit ? JNI_TRUE : JNI_FALSE,
                               effects.command_exit, (jlong)effects.command_ms);
          if ((*e)->ExceptionCheck(e)) { (*e)->ExceptionClear(e); ok = false; }
        }
      }
      if (ok && effects.tmux_detached && !call_void(e, g, "onTmuxDetached", "()V")) ok = false;
      if (!ok) break;
    }
  }

  pthread_mutex_lock(&t->q);
  t->pumping = false;
  pthread_mutex_unlock(&t->q);
  if (!attached) { /* env already valid */ }
  (*env)->DeleteGlobalRef(env, g);
}

JNIEXPORT jstring JNICALL
Java_io_github_mthli_appine_VtNative_title(JNIEnv *env, jclass cls, jlong h) {
  (void)cls;
  Tab *t = tab_get(h);
  if (!t) return NULL;
  pthread_mutex_lock(&t->term);
  size_t len = 0;
  const uint8_t *p = appine_vt_title(t->vt, &len);
  jstring s = NULL;
  if (p && len) { uint8_t *cp = malloc(len); memcpy(cp, p, len); pthread_mutex_unlock(&t->term); s = new_string_lossy(env, cp, len); free(cp); }
  else pthread_mutex_unlock(&t->term);
  return s;
}

JNIEXPORT jboolean JNICALL
Java_io_github_mthli_appine_VtNative_atPrompt(JNIEnv *env, jclass cls, jlong h) {
  (void)env; (void)cls;
  Tab *t = tab_get(h);
  if (!t) return JNI_FALSE;
  pthread_mutex_lock(&t->term);
  bool r = appine_vt_at_prompt(t->vt);
  pthread_mutex_unlock(&t->term);
  return r ? JNI_TRUE : JNI_FALSE;
}

JNIEXPORT jboolean JNICALL
Java_io_github_mthli_appine_VtNative_busy(JNIEnv *env, jclass cls, jlong h) {
  (void)env; (void)cls;
  Tab *t = tab_get(h);
  if (!t) return JNI_FALSE;
  return busy_state(t) ? JNI_TRUE : JNI_FALSE;
}

JNIEXPORT jobject JNICALL
Java_io_github_mthli_appine_VtNative_frame(JNIEnv *env, jclass cls, jlong h, jboolean full) {
  (void)cls;
  Tab *t = tab_get(h);
  if (!t) return NULL;
  bool was_dirty = atomic_exchange(&t->frame_dirty, false);
  if (!full && !was_dirty) return NULL;
  atomic_store(&t->dirty, false);
  pthread_mutex_lock(&t->render);
  bool ok;
  frame_wait_enter(t);
  pthread_mutex_lock(&t->term);
  frame_wait_exit(t);
  ok = appine_vt_frame_begin(t->vt, t->rnd, full != JNI_FALSE);
  pthread_mutex_unlock(&t->term);
  if (!ok) {
    pthread_mutex_unlock(&t->render);
    mark_frame_dirty(t);
    return NULL;
  }
  size_t len = 0;
  const uint8_t *p = appine_vt_frame_end(t->rnd, &len);
  if (p && len >= 64) {
    uint8_t flags = p[27];
    uint32_t anim = (uint32_t)p[60] | ((uint32_t)p[61] << 8) | ((uint32_t)p[62] << 16) | ((uint32_t)p[63] << 24);
    if ((flags & 0xc0) != 0 || anim > 0) mark_frame_dirty(t);
  }
  pthread_mutex_unlock(&t->render);
  if (!p) {
    mark_frame_dirty(t);
    return NULL;
  }
  jobject b = (*env)->NewDirectByteBuffer(env, (void *)p, (jlong)len);
  if (!b) mark_frame_dirty(t);
  return b;
}

JNIEXPORT jboolean JNICALL
Java_io_github_mthli_appine_VtNative_image(JNIEnv *env, jclass cls, jlong h, jint id, jlong generation, jobject bitmap) {
  (void)cls;
  Tab *t = tab_get(h);
  if (!t) return JNI_FALSE;
  AndroidBitmapInfo info;
  if (AndroidBitmap_getInfo(env, bitmap, &info) != 0 || info.format != ANDROID_BITMAP_FORMAT_RGBA_8888)
    return JNI_FALSE;
  void *pixels = NULL;
  if (AndroidBitmap_lockPixels(env, bitmap, &pixels) != 0 || !pixels) return JNI_FALSE;
  pthread_mutex_lock(&t->term);
  bool ok = appine_vt_image(t->vt, (uint32_t)id, (uint64_t)generation, pixels, info.width, info.height, info.stride);
  pthread_mutex_unlock(&t->term);
  AndroidBitmap_unlockPixels(env, bitmap);
  return ok ? JNI_TRUE : JNI_FALSE;
}

JNIEXPORT jboolean JNICALL
Java_io_github_mthli_appine_VtNative_passwordInput(JNIEnv *env, jclass cls, jlong h) {
  (void)env; (void)cls; (void)h;
  // Without a pty there is no echo detection; never claim a password field.
  return JNI_FALSE;
}

JNIEXPORT jbyteArray JNICALL
Java_io_github_mthli_appine_VtNative_resize(JNIEnv *env, jclass cls, jlong h, jint cols, jint rows, jint cw, jint ch) {
  (void)cls;
  Tab *t = tab_get(h);
  if (!t) return NULL;
  uint16_t c = (uint16_t)(cols < 1 ? 1 : (cols > 0xffff ? 0xffff : cols));
  uint16_t r = (uint16_t)(rows < 1 ? 1 : (rows > 0xffff ? 0xffff : rows));
  uint32_t w = cw < 1 ? 1 : (uint32_t)cw, hh = ch < 1 ? 1 : (uint32_t)ch;
  pthread_mutex_lock(&t->term);
  appine_vt_resize(t->vt, c, r, w, hh);
  size_t len = 0;
  const uint8_t *p = appine_vt_take_replies(t->vt, &len);
  uint8_t *copy = NULL;
  if (len) { copy = malloc(len); memcpy(copy, p, len); }
  pthread_mutex_unlock(&t->term);
  mark_frame_dirty(t);
  jbyteArray a = copy ? bytes_array(env, copy, len) : (*env)->NewByteArray(env, 0);
  free(copy);
  return a;
}

JNIEXPORT jbyteArray JNICALL
Java_io_github_mthli_appine_VtNative_key(JNIEnv *env, jclass cls, jlong h, jint key, jint mods,
                                         jint consumed, jint action, jstring text, jint unshifted) {
  (void)cls;
  Tab *t = tab_get(h);
  if (!t) return NULL;
  const char *tx = text ? (*env)->GetStringUTFChars(env, text, NULL) : NULL;
  size_t tl = tx ? strlen(tx) : 0;
  uint8_t out[128];
  pthread_mutex_lock(&t->term);
  ptrdiff_t n = appine_vt_key(t->vt, key, (uint16_t)mods, (uint16_t)consumed, action,
                              (const uint8_t *)tx, tl, (uint32_t)unshifted, out, sizeof(out));
  pthread_mutex_unlock(&t->term);
  if (tx) (*env)->ReleaseStringUTFChars(env, text, tx);
  if (n < 0) return NULL;
  return bytes_array(env, out, (size_t)n);
}

JNIEXPORT jbyteArray JNICALL
Java_io_github_mthli_appine_VtNative_paste(JNIEnv *env, jclass cls, jlong h, jstring text, jboolean allowUnsafe) {
  (void)cls;
  Tab *t = tab_get(h);
  if (!t) return NULL;
  const char *tx = (*env)->GetStringUTFChars(env, text, NULL);
  if (!tx) return NULL;
  size_t tl = strlen(tx);
  pthread_mutex_lock(&t->term);
  int32_t r = appine_vt_paste(t->vt, (const uint8_t *)tx, tl, allowUnsafe != JNI_FALSE);
  size_t len = 0;
  const uint8_t *p = NULL;
  uint8_t *copy = NULL;
  if (r == 0) {
    p = appine_vt_take_replies(t->vt, &len);
    if (len) { copy = malloc(len); memcpy(copy, p, len); }
  }
  pthread_mutex_unlock(&t->term);
  (*env)->ReleaseStringUTFChars(env, text, tx);
  if (r == 1) return NULL;
  if (r != 0) return (*env)->NewByteArray(env, 0);
  jbyteArray a = copy ? bytes_array(env, copy, len) : (*env)->NewByteArray(env, 0);
  free(copy);
  return a;
}

JNIEXPORT jbyteArray JNICALL
Java_io_github_mthli_appine_VtNative_mouse(JNIEnv *env, jclass cls, jlong h, jint action, jint button,
                                           jint mods, jfloat x, jfloat y, jboolean pressed) {
  (void)cls;
  Tab *t = tab_get(h);
  if (!t) return NULL;
  uint8_t out[64];
  pthread_mutex_lock(&t->term);
  ptrdiff_t n = appine_vt_mouse(t->vt, action, button, (uint16_t)mods, x, y, pressed != JNI_FALSE, out, sizeof(out));
  pthread_mutex_unlock(&t->term);
  if (n < 0) return NULL;
  return bytes_array(env, out, (size_t)n);
}

JNIEXPORT jboolean JNICALL
Java_io_github_mthli_appine_VtNative_mouseShiftCapture(JNIEnv *env, jclass cls, jlong h) {
  (void)env; (void)cls;
  Tab *t = tab_get(h);
  if (!t) return JNI_FALSE;
  pthread_mutex_lock(&t->term);
  bool r = appine_vt_mouse_shift_capture(t->vt);
  pthread_mutex_unlock(&t->term);
  return r ? JNI_TRUE : JNI_FALSE;
}

JNIEXPORT jbyteArray JNICALL
Java_io_github_mthli_appine_VtNative_focus(JNIEnv *env, jclass cls, jlong h, jboolean gained) {
  (void)cls;
  Tab *t = tab_get(h);
  if (!t) return NULL;
  uint8_t out[16];
  pthread_mutex_lock(&t->term);
  ptrdiff_t n = appine_vt_focus(t->vt, gained != JNI_FALSE, out, sizeof(out));
  pthread_mutex_unlock(&t->term);
  if (n < 0) return NULL;
  return bytes_array(env, out, (size_t)n);
}

JNIEXPORT void JNICALL
Java_io_github_mthli_appine_VtNative_scroll(JNIEnv *env, jclass cls, jlong h, jint delta) {
  (void)env; (void)cls;
  Tab *t = tab_get(h);
  if (!t) return;
  pthread_mutex_lock(&t->term);
  appine_vt_scroll(t->vt, delta);
  pthread_mutex_unlock(&t->term);
  mark_frame_dirty(t);
}

JNIEXPORT void JNICALL
Java_io_github_mthli_appine_VtNative_jumpPrompt(JNIEnv *env, jclass cls, jlong h, jint delta) {
  (void)env; (void)cls;
  Tab *t = tab_get(h);
  if (!t) return;
  pthread_mutex_lock(&t->term);
  appine_vt_jump_prompt(t->vt, delta);
  pthread_mutex_unlock(&t->term);
  mark_frame_dirty(t);
}

JNIEXPORT jboolean JNICALL
Java_io_github_mthli_appine_VtNative_gesturePress(JNIEnv *env, jclass cls, jlong h, jint behavior,
                                                  jint x, jint y, jfloat px, jfloat py) {
  (void)env; (void)cls;
  Tab *t = tab_get(h);
  if (!t) return JNI_FALSE;
  pthread_mutex_lock(&t->term);
  bool ok = appine_vt_gesture_press(t->vt, behavior, (uint16_t)x, (uint16_t)y, px, py);
  pthread_mutex_unlock(&t->term);
  mark_frame_dirty(t);
  return ok ? JNI_TRUE : JNI_FALSE;
}

JNIEXPORT jboolean JNICALL
Java_io_github_mthli_appine_VtNative_gestureDrag(JNIEnv *env, jclass cls, jlong h, jint x, jint y,
                                                 jfloat px, jfloat py) {
  (void)env; (void)cls;
  Tab *t = tab_get(h);
  if (!t) return JNI_FALSE;
  pthread_mutex_lock(&t->term);
  bool ok = appine_vt_gesture_drag(t->vt, (uint16_t)x, (uint16_t)y, px, py);
  pthread_mutex_unlock(&t->term);
  mark_frame_dirty(t);
  return ok ? JNI_TRUE : JNI_FALSE;
}

JNIEXPORT void JNICALL
Java_io_github_mthli_appine_VtNative_gestureEnd(JNIEnv *env, jclass cls, jlong h) {
  (void)env; (void)cls;
  Tab *t = tab_get(h);
  if (!t) return;
  pthread_mutex_lock(&t->term);
  appine_vt_gesture_end(t->vt);
  pthread_mutex_unlock(&t->term);
  mark_frame_dirty(t);
}

JNIEXPORT jint JNICALL
Java_io_github_mthli_appine_VtNative_mousePress(JNIEnv *env, jclass cls, jlong h, jint x, jint y,
                                                jfloat px, jfloat py, jlong timeNs, jlong intervalNs, jboolean output) {
  (void)env; (void)cls;
  Tab *t = tab_get(h);
  if (!t) return 0;
  pthread_mutex_lock(&t->term);
  int32_t n = appine_vt_mouse_press(t->vt, (uint16_t)x, (uint16_t)y, px, py,
                                    timeNs > 0 ? (uint64_t)timeNs : 0,
                                    intervalNs > 0 ? (uint64_t)intervalNs : 0, output != JNI_FALSE);
  pthread_mutex_unlock(&t->term);
  mark_frame_dirty(t);
  return n;
}

JNIEXPORT jint JNICALL
Java_io_github_mthli_appine_VtNative_mouseDrag(JNIEnv *env, jclass cls, jlong h, jint x, jint y,
                                               jfloat px, jfloat py, jboolean rectangle) {
  (void)env; (void)cls;
  Tab *t = tab_get(h);
  if (!t) return -1;
  pthread_mutex_lock(&t->term);
  int32_t n = appine_vt_mouse_drag(t->vt, (uint16_t)x, (uint16_t)y, px, py, rectangle != JNI_FALSE);
  pthread_mutex_unlock(&t->term);
  mark_frame_dirty(t);
  return n;
}

JNIEXPORT jint JNICALL
Java_io_github_mthli_appine_VtNative_mouseRelease(JNIEnv *env, jclass cls, jlong h, jint x, jint y) {
  (void)env; (void)cls;
  Tab *t = tab_get(h);
  if (!t) return 0;
  pthread_mutex_lock(&t->term);
  int32_t n = appine_vt_mouse_release(t->vt, x, y);
  pthread_mutex_unlock(&t->term);
  mark_frame_dirty(t);
  return n;
}

JNIEXPORT jboolean JNICALL
Java_io_github_mthli_appine_VtNative_selectContext(JNIEnv *env, jclass cls, jlong h, jint x, jint y) {
  (void)env; (void)cls;
  Tab *t = tab_get(h);
  if (!t) return JNI_FALSE;
  pthread_mutex_lock(&t->term);
  bool ok = appine_vt_select_context(t->vt, (uint16_t)x, (uint16_t)y);
  pthread_mutex_unlock(&t->term);
  mark_frame_dirty(t);
  return ok ? JNI_TRUE : JNI_FALSE;
}

JNIEXPORT jboolean JNICALL
Java_io_github_mthli_appine_VtNative_selectGrab(JNIEnv *env, jclass cls, jlong h, jboolean end) {
  (void)env; (void)cls;
  Tab *t = tab_get(h);
  if (!t) return JNI_FALSE;
  pthread_mutex_lock(&t->term);
  bool ok = appine_vt_select_grab(t->vt, end != JNI_FALSE);
  pthread_mutex_unlock(&t->term);
  mark_frame_dirty(t);
  return ok ? JNI_TRUE : JNI_FALSE;
}

JNIEXPORT jboolean JNICALL
Java_io_github_mthli_appine_VtNative_selectTo(JNIEnv *env, jclass cls, jlong h, jint x, jint y) {
  (void)env; (void)cls;
  Tab *t = tab_get(h);
  if (!t) return JNI_FALSE;
  pthread_mutex_lock(&t->term);
  bool ok = appine_vt_select_to(t->vt, (uint16_t)x, (uint16_t)y);
  pthread_mutex_unlock(&t->term);
  mark_frame_dirty(t);
  return ok ? JNI_TRUE : JNI_FALSE;
}

JNIEXPORT jboolean JNICALL
Java_io_github_mthli_appine_VtNative_selectAdjust(JNIEnv *env, jclass cls, jlong h, jint adjustment) {
  (void)env; (void)cls;
  Tab *t = tab_get(h);
  if (!t) return JNI_FALSE;
  pthread_mutex_lock(&t->term);
  bool ok = appine_vt_select_adjust(t->vt, adjustment);
  pthread_mutex_unlock(&t->term);
  mark_frame_dirty(t);
  return ok ? JNI_TRUE : JNI_FALSE;
}

JNIEXPORT jboolean JNICALL
Java_io_github_mthli_appine_VtNative_selectRectangle(JNIEnv *env, jclass cls, jlong h, jboolean on) {
  (void)env; (void)cls;
  Tab *t = tab_get(h);
  if (!t) return JNI_FALSE;
  pthread_mutex_lock(&t->term);
  bool ok = appine_vt_select_rectangle(t->vt, on != JNI_FALSE);
  pthread_mutex_unlock(&t->term);
  mark_frame_dirty(t);
  return ok ? JNI_TRUE : JNI_FALSE;
}

JNIEXPORT jboolean JNICALL
Java_io_github_mthli_appine_VtNative_selectAll(JNIEnv *env, jclass cls, jlong h) {
  (void)env; (void)cls;
  Tab *t = tab_get(h);
  if (!t) return JNI_FALSE;
  pthread_mutex_lock(&t->term);
  bool ok = appine_vt_select_all(t->vt);
  pthread_mutex_unlock(&t->term);
  mark_frame_dirty(t);
  return ok ? JNI_TRUE : JNI_FALSE;
}

JNIEXPORT jboolean JNICALL
Java_io_github_mthli_appine_VtNative_outputAt(JNIEnv *env, jclass cls, jlong h, jint x, jint y) {
  (void)env; (void)cls;
  Tab *t = tab_get(h);
  if (!t) return JNI_FALSE;
  pthread_mutex_lock(&t->term);
  bool ok = appine_vt_output_at(t->vt, (uint16_t)x, (uint16_t)y);
  pthread_mutex_unlock(&t->term);
  return ok ? JNI_TRUE : JNI_FALSE;
}

JNIEXPORT jboolean JNICALL
Java_io_github_mthli_appine_VtNative_selectOutput(JNIEnv *env, jclass cls, jlong h) {
  (void)env; (void)cls;
  Tab *t = tab_get(h);
  if (!t) return JNI_FALSE;
  pthread_mutex_lock(&t->term);
  bool ok = appine_vt_select_output(t->vt);
  pthread_mutex_unlock(&t->term);
  mark_frame_dirty(t);
  return ok ? JNI_TRUE : JNI_FALSE;
}

JNIEXPORT void JNICALL
Java_io_github_mthli_appine_VtNative_selectClear(JNIEnv *env, jclass cls, jlong h) {
  (void)env; (void)cls;
  Tab *t = tab_get(h);
  if (!t) return;
  pthread_mutex_lock(&t->term);
  appine_vt_select_clear(t->vt);
  pthread_mutex_unlock(&t->term);
  mark_frame_dirty(t);
}

JNIEXPORT jstring JNICALL
Java_io_github_mthli_appine_VtNative_copy(JNIEnv *env, jclass cls, jlong h) {
  (void)cls;
  Tab *t = tab_get(h);
  if (!t) return NULL;
  pthread_mutex_lock(&t->term);
  size_t len = 0;
  const uint8_t *p = appine_vt_copy(t->vt, &len);
  jstring s = NULL;
  if (p && len) {
    uint8_t *cp = malloc(len);
    if (cp) { memcpy(cp, p, len); pthread_mutex_unlock(&t->term); s = new_string_lossy(env, cp, len); free(cp); return s; }
  }
  pthread_mutex_unlock(&t->term);
  return s;
}

JNIEXPORT jstring JNICALL
Java_io_github_mthli_appine_VtNative_link(JNIEnv *env, jclass cls, jlong h, jint x, jint y) {
  (void)cls;
  Tab *t = tab_get(h);
  if (!t) return NULL;
  pthread_mutex_lock(&t->term);
  size_t len = 0;
  const uint8_t *p = appine_vt_link(t->vt, (uint16_t)x, (uint16_t)y, &len);
  jstring s = NULL;
  if (p && len) {
    uint8_t *cp = malloc(len);
    if (cp) { memcpy(cp, p, len); pthread_mutex_unlock(&t->term); s = new_string_lossy(env, cp, len); free(cp); return s; }
  }
  pthread_mutex_unlock(&t->term);
  return s;
}

JNIEXPORT jbyteArray JNICALL
Java_io_github_mthli_appine_VtNative_promptClick(JNIEnv *env, jclass cls, jlong h, jint x, jint y) {
  (void)cls;
  Tab *t = tab_get(h);
  if (!t) return NULL;
  pthread_mutex_lock(&t->term);
  bool ok = appine_vt_prompt_click(t->vt, (uint16_t)x, (uint16_t)y);
  size_t len = 0;
  const uint8_t *p = NULL;
  uint8_t *copy = NULL;
  if (ok) {
    p = appine_vt_take_replies(t->vt, &len);
    if (len) { copy = malloc(len); memcpy(copy, p, len); }
  }
  pthread_mutex_unlock(&t->term);
  if (!ok) return NULL;
  jbyteArray a = copy ? bytes_array(env, copy, len) : (*env)->NewByteArray(env, 0);
  free(copy);
  return a;
}

JNIEXPORT jboolean JNICALL
Java_io_github_mthli_appine_VtNative_search(JNIEnv *env, jclass cls, jlong h, jstring needle) {
  (void)cls;
  Tab *t = tab_get(h);
  if (!t || !needle) return JNI_FALSE;
  const char *tx = (*env)->GetStringUTFChars(env, needle, NULL);
  if (!tx) return JNI_FALSE;
  size_t tl = strlen(tx);
  pthread_mutex_lock(&t->term);
  bool ok = appine_vt_search(t->vt, (const uint8_t *)tx, tl);
  pthread_mutex_unlock(&t->term);
  (*env)->ReleaseStringUTFChars(env, needle, tx);
  mark_frame_dirty(t);
  return ok ? JNI_TRUE : JNI_FALSE;
}

JNIEXPORT jboolean JNICALL
Java_io_github_mthli_appine_VtNative_searchSelect(JNIEnv *env, jclass cls, jlong h, jboolean older) {
  (void)env; (void)cls;
  Tab *t = tab_get(h);
  if (!t) return JNI_FALSE;
  pthread_mutex_lock(&t->term);
  bool ok = appine_vt_search_select(t->vt, older != JNI_FALSE);
  pthread_mutex_unlock(&t->term);
  mark_frame_dirty(t);
  return ok ? JNI_TRUE : JNI_FALSE;
}

JNIEXPORT jintArray JNICALL
Java_io_github_mthli_appine_VtNative_searchRows(JNIEnv *env, jclass cls, jlong h) {
  (void)cls;
  Tab *t = tab_get(h);
  if (!t) return NULL;
  pthread_mutex_lock(&t->term);
  size_t len = 0;
  int64_t selected = -1;
  const uint32_t *p = appine_vt_search_rows(t->vt, &len, &selected);
  uint32_t *copy = NULL;
  if (len && p) { copy = malloc(len * sizeof(uint32_t)); memcpy(copy, p, len * sizeof(uint32_t)); }
  pthread_mutex_unlock(&t->term);
  jintArray a = (*env)->NewIntArray(env, (jsize)(len + 1));
  if (a) {
    jint first = selected > 0x7fffffff ? -1 : (jint)selected;
    (*env)->SetIntArrayRegion(env, a, 0, 1, &first);
    if (copy) {
      jint *tmp = malloc(len * sizeof(jint));
      for (size_t i = 0; i < len; i++) tmp[i] = copy[i] > 0x7fffffff ? 0x7fffffff : (jint)copy[i];
      (*env)->SetIntArrayRegion(env, a, 1, (jsize)len, tmp);
      free(tmp);
    }
  }
  free(copy);
  return a;
}

JNIEXPORT void JNICALL
Java_io_github_mthli_appine_VtNative_searchEnd(JNIEnv *env, jclass cls, jlong h) {
  (void)env; (void)cls;
  Tab *t = tab_get(h);
  if (!t) return;
  pthread_mutex_lock(&t->term);
  appine_vt_search_end(t->vt);
  pthread_mutex_unlock(&t->term);
  mark_frame_dirty(t);
}

JNIEXPORT jint JNICALL
Java_io_github_mthli_appine_VtNative_clear(JNIEnv *env, jclass cls, jlong h) {
  (void)env; (void)cls;
  Tab *t = tab_get(h);
  if (!t) return -1;
  pthread_mutex_lock(&t->term);
  int32_t r = appine_vt_clear(t->vt);
  pthread_mutex_unlock(&t->term);
  mark_frame_dirty(t);
  return r;
}

JNIEXPORT jlong JNICALL
Java_io_github_mthli_appine_VtNative_reset(JNIEnv *env, jclass cls, jlong h) {
  (void)env; (void)cls;
  Tab *t = tab_get(h);
  if (!t) return 0;
  pthread_mutex_lock(&t->term);
  uint64_t gen = 0;
  bool prompt = appine_vt_reset(t->vt, &gen);
  pthread_mutex_unlock(&t->term);
  mark_frame_dirty(t);
  jlong g = (jlong)(gen & 0x7fffffffffffffffULL);
  if (g < 1) g = 1;
  return prompt ? g : -g;
}

JNIEXPORT jboolean JNICALL
Java_io_github_mthli_appine_VtNative_message(JNIEnv *env, jclass cls, jlong h, jstring text) {
  (void)cls;
  Tab *t = tab_get(h);
  if (!t || !text) return JNI_FALSE;
  const char *tx = (*env)->GetStringUTFChars(env, text, NULL);
  if (!tx) return JNI_FALSE;
  size_t tl = strlen(tx);
  pthread_mutex_lock(&t->term);
  bool ok = appine_vt_message(t->vt, (const uint8_t *)tx, tl);
  pthread_mutex_unlock(&t->term);
  (*env)->ReleaseStringUTFChars(env, text, tx);
  if (ok) mark_frame_dirty(t);
  return ok ? JNI_TRUE : JNI_FALSE;
}

JNIEXPORT jstring JNICALL
Java_io_github_mthli_appine_VtNative_transcript(JNIEnv *env, jclass cls, jlong h) {
  (void)cls;
  Tab *t = tab_get(h);
  if (!t) return NULL;
  pthread_mutex_lock(&t->term);
  size_t len = 0;
  const uint8_t *p = appine_vt_transcript(t->vt, &len);
  jstring s = NULL;
  if (p && len) {
    uint8_t *cp = malloc(len);
    if (cp) { memcpy(cp, p, len); pthread_mutex_unlock(&t->term); s = new_string_lossy(env, cp, len); free(cp); return s; }
  }
  pthread_mutex_unlock(&t->term);
  return s;
}

JNIEXPORT jbyteArray JNICALL
Java_io_github_mthli_appine_VtNative_snapshot(JNIEnv *env, jclass cls, jlong h) {
  (void)cls;
  Tab *t = tab_get(h);
  if (!t) return NULL;
  pthread_mutex_lock(&t->term);
  uint8_t *data = NULL;
  size_t len = 0;
  uint64_t seq = 0;
  int32_t taken = appine_vt_snapshot(t->vt, &data, &len, &seq);
  jbyteArray a = NULL;
  if (taken == 0) {
    pthread_mutex_unlock(&t->term);
    return NULL;
  } else if (taken == 1) {
    a = bytes_array(env, data, len);
    appine_vt_free_snapshot(data, len);
    if (a) appine_vt_snapshot_committed(t->vt, seq);
  } else {
    a = (*env)->NewByteArray(env, 0);
  }
  pthread_mutex_unlock(&t->term);
  return a;
}

JNIEXPORT jstring JNICALL
Java_io_github_mthli_appine_VtNative_version(JNIEnv *env, jclass cls) {
  (void)cls;
  size_t len = 0;
  const uint8_t *p = appine_vt_version(&len);
  if (!p || !len) return (*env)->NewStringUTF(env, "");
  return new_string_lossy(env, p, len);
}

JNIEXPORT jboolean JNICALL
Java_io_github_mthli_appine_VtNative_recentlyActive(JNIEnv *env, jclass cls, jlong h, jlong withinMs) {
  (void)env; (void)cls;
  Tab *t = tab_get(h);
  if (!t) return JNI_FALSE;
  int64_t last = (int64_t)atomic_load(&t->last_output_ms);
  if (last == 0) return JNI_FALSE;
  int64_t now = mono_ms();
  return (now - last <= withinMs) ? JNI_TRUE : JNI_FALSE;
}

JNIEXPORT void JNICALL
Java_io_github_mthli_appine_VtNative_compressAll(JNIEnv *env, jclass cls, jlong exclude) {
  (void)env; (void)cls;
  pthread_mutex_lock(&TABS_L);
  Tab *list[MAX_TABS];
  int n = 0;
  for (int i = 0; i < MAX_TABS; i++)
    if (TABS[i] && (exclude == 0 || TABS[i]->id != exclude)) list[n++] = TABS[i];
  pthread_mutex_unlock(&TABS_L);
  for (int i = 0; i < n; i++) {
    pthread_mutex_lock(&list[i]->term);
    appine_vt_compress_all(list[i]->vt);
    pthread_mutex_unlock(&list[i]->term);
  }
}

JNIEXPORT void JNICALL
Java_io_github_mthli_appine_VtNative_dropImages(JNIEnv *env, jclass cls, jlong h) {
  (void)env; (void)cls;
  Tab *t = tab_get(h);
  if (!t) return;
  pthread_mutex_lock(&t->term);
  appine_vt_drop_images(t->vt);
  pthread_mutex_unlock(&t->term);
  mark_frame_dirty(t);
}

JNIEXPORT void JNICALL
Java_io_github_mthli_appine_VtNative_destroy(JNIEnv *env, jclass cls, jlong h) {
  (void)env; (void)cls;
  Tab *t = tab_get(h);
  if (!t) return;
  atomic_store(&t->alive, false);
  queue_signal(t); // wake a waiting pump so it can return
  // Give a running pump a moment to leave the terminal; vt.c frees safely afterwards since the
  // pump only touches the tab under its locks, and we take them before freeing.
  for (int i = 0; i < 100; i++) {
    pthread_mutex_lock(&t->q);
    bool pumping = t->pumping;
    pthread_mutex_unlock(&t->q);
    if (!pumping) break;
    struct timespec ts = {0, 10 * 1000 * 1000};
    nanosleep(&ts, NULL);
  }
  pthread_mutex_lock(&t->term);
  pthread_mutex_lock(&t->render);
  appine_vt_render_free(t->rnd);
  appine_vt_free(t->vt);
  pthread_mutex_unlock(&t->render);
  pthread_mutex_unlock(&t->term);
  tab_remove(h);
  pthread_mutex_destroy(&t->term);
  pthread_mutex_destroy(&t->render);
  pthread_mutex_destroy(&t->gate);
  pthread_cond_destroy(&t->gate_cond);
  pthread_mutex_destroy(&t->q);
  pthread_cond_destroy(&t->q_cond);
  free(t->in);
  free(t);
}
