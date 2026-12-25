/* vsh - Vela Shell：POSIX 风格 shell
 * 特性：管道 |、重定向 < > >> 2> &>、后台 &、命令序列 ; && ||、
 *       变量赋值/$VAR/${VAR}/$?/$!、命令替换 $(...) 与 `...`、
 *       内建：cd pwd echo export env exit which history jobs wait kill true false
 *       通配符 * ? [..]、引号 ' "、行编辑（退格）
 */
#include <stdio.h>
#include <ctype.h>
#include <stdlib.h>
#include <string.h>
#include <unistd.h>
#include <fcntl.h>
#include <errno.h>
#include <signal.h>
#include <sys/wait.h>
#include <sys/types.h>
#include <dirent.h>

#define MAXLINE 4096
static int bi_alias(char **a, int n);
static int bi_unalias(char **a, int n);
#define MAXARGS 64
#define MAXJOBS 64

int g_status = 0;
char *g_hist[512]; int g_nhist = 0;
static char *g_vars[256]; static char *g_vals[256]; static int g_nvars = 0;
static char g_cwd[MAXLINE] = "/";
static volatile sig_atomic_t g_last_bg = 0;

struct job { pid_t pid; char cmd[MAXLINE]; int running; };
static struct job g_jobs[MAXJOBS]; static int g_njobs = 0;

/* ---------- 变量 ---------- */
static void var_set(const char *k, const char *v) {
    for (int i = 0; i < g_nvars; i++)
        if (!strcmp(g_vars[i], k)) { free(g_vals[i]); g_vals[i] = strdup(v); return; }
    if (g_nvars < 256) { g_vars[g_nvars] = strdup(k); g_vals[g_nvars] = strdup(v); g_nvars++; }
    setenv(k, v, 1);
}
static const char *var_get(const char *k) {
    if (!strcmp(k, "?")) { static char b[16]; snprintf(b, 16, "%d", g_status); return b; }
    if (!strcmp(k, "!")) { static char b[16]; snprintf(b, 16, "%d", g_last_bg); return b; }
    if (!strcmp(k, "$")) { static char b[16]; snprintf(b, 16, "%d", getpid()); return b; }
    for (int i = 0; i < g_nvars; i++) if (!strcmp(g_vars[i], k)) return g_vals[i];
    const char *e = getenv(k); if (e) return e;
    return NULL;
}

/* ---------- 简单动态串 ---------- */
typedef struct { char *s; int n, cap; } SB;
static void sb_init(SB *b) { b->cap = 128; b->n = 0; b->s = malloc(128); b->s[0] = 0; }
static void sb_putc(SB *b, char c) {
    if (b->n + 2 > b->cap) { b->cap *= 2; b->s = realloc(b->s, b->cap); }
    b->s[b->n++] = c; b->s[b->n] = 0;
}
static void sb_puts(SB *b, const char *t) { while (*t) sb_putc(b, *t++); }

/* ---------- 命令替换 ---------- */
static char *cmd_subst(const char *cmd) {
    /* 临时文件实现：避免 fork+pipe 死锁 */
    const char *tmp = "/tmp/.vsh_sub.out";
    unlink(tmp);
    int fd = open(tmp, O_WRONLY|O_CREAT|O_TRUNC, 0644);
    if (fd < 0) return strdup("");
    pid_t p = fork();
    if (p == 0) {
        dup2(fd, 1); close(fd);
        fprintf(stderr, "[child %d] exec /bin/vsh -c %s\n", getpid(), cmd);
        execl("/bin/vsh", "vsh", "-c", cmd, (char*)NULL);
        fprintf(stderr, "[child %d] exec FAILED %s\n", getpid(), strerror(errno));
        _exit(127);
    }
    close(fd);
    int st; waitpid(p, &st, 0);
    fd = open(tmp, O_RDONLY);
    if (fd < 0) return strdup("");
    SB out; sb_init(&out);
    char buf[256]; ssize_t r;
    while ((r = read(fd, buf, 256)) > 0)
        for (ssize_t i = 0; i < r; i++) {
            if (buf[i] == '\n') sb_puts(&out, " "); else if (buf[i]) sb_putc(&out, buf[i]);
        }
    close(fd); unlink(tmp);
    while (out.n > 0 && (out.s[out.n-1] == ' ' || out.s[out.n-1] == '\t')) out.s[--out.n] = 0;
    return out.s;
}

/* ---------- 分词（含引号/替换） ---------- */
/* 返回 token 数组；支持单双引号、$VAR、$(cmd)、`cmd` */
static char **tokenize(const char *line, int *ntok) {
    char **toks = malloc(sizeof(char*) * MAXARGS);
    int n = 0; const char *p = line;
    while (*p) {
        while (*p == ' ' || *p == '\t') p++;
        if (!*p) break;
        if (strchr(";|&()", *p) && !(*p == '&' && p[1] == '>')) {
            /* 双字符操作符 >> << 2> &> && || */
            if ((*p == '&' && p[1] == '&') || (*p == '|' && p[1] == '|')) {
                toks[n++] = strndup(p, 2); p += 2; continue;
            }
            if (*p == '>' && p[1] == '>') {
                if (n > 0 && !strcmp(toks[n-1], "2")) { /* 2>> */ free(toks[n-1]); toks[n-1] = strdup("2>>"); p += 2; continue; }
                toks[n++] = strdup(">>"); p += 2; continue;
            }
            toks[n++] = strndup(p, 1); p++; continue;
        }
        SB t; sb_init(&t);
        while (*p && *p != ' ' && *p != '\t' && !strchr(";|&()", *p)) {
            if (*p == '\'') { p++; while (*p && *p != '\'') sb_putc(&t, *p++); if (*p) p++; }
            else if (*p == '"') {
                p++;
                while (*p && *p != '"') {
                    if (*p == '$' && p[1] == '(') {
                        const char *q = p + 2; int depth = 1;
                        while (*q && depth) { if (*q == '(') depth++; if (*q == ')') depth--; if (depth) q++; }
                        char *sub = malloc(q - p - 1 + 1); memcpy(sub, p + 2, q - p - 1); sub[q - p - 1] = 0;
                        char *res = cmd_subst(sub); free(sub); sb_puts(&t, res); free(res);
                        p = (*q == ')') ? q + 1 : q;
                    } else if (*p == '$') {
                        p++; SB k; sb_init(&k);
                        if (*p == '{') { p++; while (*p && *p != '}') sb_putc(&k, *p++); if (*p) p++; }
                        else while (*p && (isalnum((unsigned char)*p) || *p == '_' || *p == '?' || *p == '!' || *p == '$')) sb_putc(&k, *p++);
                        const char *v = var_get(k.s); if (v) sb_puts(&t, v); free(k.s);
                    } else sb_putc(&t, *p++);
                }
                if (*p) p++;
            }
            else if (*p == '$' && p[1] == '(') {
                const char *q = p + 2; int depth = 1;
                while (*q && depth) { if (*q == '(') depth++; if (*q == ')') depth--; if (depth) q++; }
                int sl = (int)(q - p - 2); char *sub = malloc(sl + 1); memcpy(sub, p + 2, sl); sub[sl] = 0;
                char *res = cmd_subst(sub); free(sub); sb_puts(&t, res); free(res);
                p = (*q == ')') ? q + 1 : q;
            }
            else if (*p == '$') {
                p++; SB k; sb_init(&k);
                if (*p == '{') { p++; while (*p && *p != '}') sb_putc(&k, *p++); if (*p) p++; }
                else while (*p && (isalnum((unsigned char)*p) || *p == '_' || *p == '?' || *p == '!' || *p == '$')) sb_putc(&k, *p++);
                const char *v = var_get(k.s); if (v) sb_puts(&t, v); free(k.s);
            }
            else if (*p == '`') {
                p++; const char *q = p; while (*q && *q != '`') q++;
                char *sub = malloc(q - p + 1); memcpy(sub, p, q - p); sub[q - p] = 0;
                char *res = cmd_subst(sub); free(sub); sb_puts(&t, res); free(res);
                p = (*q == '`') ? q + 1 : q;
            }
            else sb_putc(&t, *p++);
        }
        toks[n++] = t.s;
        if (n >= MAXARGS - 1) break;
    }
    toks[n] = NULL; *ntok = n;
    return toks;
}

/* ---------- glob 展开 ---------- */
static int glob_match(const char *pat, const char *str) {
    while (*pat) {
        if (*pat == '*') { pat++; if (!*pat) return 1;
            for (const char *s = str; ; s++) { if (glob_match(pat, s)) return 1; if (!*s) return 0; } }
        if (*pat == '?') { if (!*str) return 0; pat++; str++; continue; }
        if (*pat == '[') {
            const char *e = strchr(pat + 1, ']'); if (!e) { if (*pat != *str) return 0; pat++; str++; continue; }
            int ok = 0; for (const char *c = pat + 1; c < e; c++) if (*c == *str) ok = 1;
            if (!ok) return 0; pat = e + 1; str++; continue;
        }
        if (*pat != *str) return 0;
        pat++; str++;
    }
    return !*str;
}
static char **expand_globs(char **toks, int *ntok) {
    char **out = malloc(sizeof(char*) * MAXARGS * 2); int n = 0;
    for (int i = 0; i < *ntok; i++) {
        if (strchr(toks[i], '*') || strchr(toks[i], '?') || strchr(toks[i], '[')) {
            DIR *d = opendir(g_cwd); struct dirent *e; int matched = 0;
            if (d) {
                while ((e = readdir(d)))
                    if (glob_match(toks[i], e->d_name) && e->d_name[0] != '.') {
                        out[n++] = strdup(e->d_name); matched++;
                    }
                closedir(d);
            }
            if (!matched) out[n++] = toks[i];
            else free(toks[i]);
        } else out[n++] = toks[i];
        if (n >= MAXARGS * 2 - 2) break;
    }
    out[n] = NULL; *ntok = n;
    return out;
}

/* ---------- 内建命令 ---------- */
static int bi_pwd(char **a, int n) { printf("%s\n", g_cwd); return 0; }
static int bi_cd(char **a, int n) {
    const char *t = n > 1 ? a[1] : var_get("HOME");
    if (n > 1 && !strcmp(a[1], "-")) {
        t = var_get("OLDPWD");
        if (!t || !*t) { printf("cd: OLDPWD not set\n"); return 1; }
        printf("%s\n", t);
    }
    if (!t || !*t) { fprintf(stderr, "cd: no target\n"); return 1; }
    char old[MAXLINE]; strncpy(old, g_cwd, MAXLINE-1); old[MAXLINE-1] = 0;
    if (chdir(t) < 0) { fprintf(stderr, "cd: %s: %s\n", t, strerror(errno)); return 1; }
    var_set("OLDPWD", old);
    /* 自管 cwd（不信任 getcwd：glibc 可能 fallback 宿主 procfs） */
    char cp[MAXLINE]; strncpy(cp, t, MAXLINE-1); cp[MAXLINE-1] = 0;
    char base[MAXLINE];
    if (cp[0] == '/') strcpy(base, "");
    else { strncpy(base, g_cwd, MAXLINE-1); base[MAXLINE-1]=0; }
    char full[MAXLINE]; snprintf(full, MAXLINE, "%s%s%s", base, base[0] && base[strlen(base)-1] != '/' ? "/" : "", cp);
    char *parts[MAXARGS]; int np = 0;
    for (char *seg = strtok(full, "/"); seg; seg = strtok(NULL, "/")) {
        if (!strcmp(seg, "..")) { if (np > 0) np--; }
        else if (strcmp(seg, ".")) parts[np++] = seg;
    }
    char canon[MAXLINE] = "";
    for (int i = 0; i < np; i++) { strcat(canon, "/"); strcat(canon, parts[i]); }
    strcpy(g_cwd, canon[0] ? canon : "/");
    var_set("PWD", g_cwd); return 0;
}
static int bi_echo(char **a, int n) {
    int nl = 1, i = 1;
    if (n > 1 && !strcmp(a[1], "-n")) { nl = 0; i = 2; }
    for (; i < n; i++) printf("%s%s", a[i], i + 1 < n ? " " : "");
    if (nl) printf("\n");
    return 0;
}
static int bi_export(char **a, int n) {
    for (int i = 1; i < n; i++) {
        char *eq = strchr(a[i], '=');
        if (eq) { *eq = 0; var_set(a[i], eq + 1); setenv(a[i], eq + 1, 1); }
        else { const char *v = var_get(a[i]); if (v) setenv(a[i], v, 1); }
    }
    return 0;
}
static int bi_env(char **a, int n) { extern char **environ; for (char **e = environ; *e; e++) printf("%s\n", *e); return 0; }
static int bi_which(char **a, int n) {
    if (n < 2) return 1;
    char path[MAXLINE]; snprintf(path, MAXLINE, "%s/%s", g_cwd, a[1]);
    if (access(path, X_OK) == 0) { printf("%s\n", path); return 0; }
    const char *pv = var_get("PATH"); if (!pv) pv = "/bin:/sbin:/usr/bin";
    char *p = strdup(pv);
    for (char *d = strtok(p, ":"); d; d = strtok(NULL, ":")) {
        snprintf(path, MAXLINE, "%s/%s", d, a[1]);
        if (access(path, X_OK) == 0) { printf("%s\n", path); free(p); return 0; }
    }
    free(p); fprintf(stderr, "which: %s not found\n", a[1]); return 1;
}
static int bi_history(char **a, int n) {
    for (int i = 0; i < g_nhist; i++) printf("%4d  %s\n", i + 1, g_hist[i]);
    return 0;
}
static int bi_jobs(char **a, int n) {
    for (int i = 0; i < g_njobs; i++)
        if (g_jobs[i].running) printf("[%d] %d running  %s\n", i + 1, g_jobs[i].pid, g_jobs[i].cmd);
    return 0;
}
static int bi_wait(char **a, int n) {
    int st; while (wait(&st) > 0) ;
    return 0;
}
static int bi_kill(char **a, int n) {
    if (n < 2) return 1;
    pid_t p = atoi(a[1][0] == '%' ? a[1] + 1 : a[1]);
    if (a[1][0] == '%') { if (p < 1 || p > g_njobs) return 1; p = g_jobs[p-1].pid; }
    return kill(p, n > 2 ? atoi(a[2]) : 15) == 0 ? 0 : 1;
}
static int bi_true(char **a, int n) { return 0; }
static int bi_false(char **a, int n) { return 1; }

struct builtin { const char *name; int (*fn)(char**, int); };
static const struct builtin g_bis[] = {
    {"alias", bi_alias}, {"unalias", bi_unalias},
    {"cd", bi_cd}, {"pwd", bi_pwd}, {"echo", bi_echo}, {"export", bi_export},
    {"env", bi_env}, {"which", bi_which}, {"history", bi_history},
    {"jobs", bi_jobs}, {"wait", bi_wait}, {"kill", bi_kill},
    {"true", bi_true}, {"false", bi_false}, {NULL, NULL}
};
static int run_builtin(char **argv, int argc) {
    for (int i = 0; g_bis[i].name; i++)
        if (!strcmp(argv[0], g_bis[i].name)) return g_bis[i].fn(argv, argc);
    return -1;
}

/* ---------- 执行 ---------- */
static int exec_pipeline(char **toks, int ntok, int bg);

/* 重定向解析：返回处理后的 argv；失败 NULL */
static int apply_redirs(char **toks, int ntok, char **argv) {
    int argc = 0;
    for (int i = 0; i < ntok; i++) {
        if (!strcmp(toks[i], "<") || !strcmp(toks[i], ">") || !strcmp(toks[i], ">>") ||
            !strcmp(toks[i], "2>") || !strcmp(toks[i], "2>>") || !strcmp(toks[i], "&>")) {
            if (i + 1 >= ntok) { fprintf(stderr, "syntax error near %s\n", toks[i]); return -1; }
            int fd; const char *f = toks[i + 1];
            if (!strcmp(toks[i], "<")) fd = open(f, O_RDONLY);
            else if (!strcmp(toks[i], ">>")) fd = open(f, O_WRONLY|O_CREAT|O_APPEND, 0644);
            else if (!strcmp(toks[i], "2>>")) fd = open(f, O_WRONLY|O_CREAT|O_APPEND, 0644);
            else if (!strcmp(toks[i], "&>")) fd = open(f, O_WRONLY|O_CREAT|O_TRUNC, 0644);
            else fd = open(f, O_WRONLY|O_CREAT|O_TRUNC, 0644);
            if (fd < 0) { fprintf(stderr, "%s: %s\n", f, strerror(errno)); return -1; }
            if (!strcmp(toks[i], "<")) dup2(fd, 0);
            else if (!strcmp(toks[i], "2>") || !strcmp(toks[i], "2>>")) dup2(fd, 2);
            else if (!strcmp(toks[i], "&>")) { dup2(fd, 1); dup2(fd, 2); }
            else dup2(fd, 1);
            close(fd); i++;
        } else argv[argc++] = toks[i];
    }
    argv[argc] = NULL;
    return argc;
}

static int run_single(char **toks, int ntok, int bg, int in_fd, int out_fd) {
    char *argv[MAXARGS]; int argc = apply_redirs(toks, ntok, argv);
    if (argc < 0) return 2;
    if (argc == 0) return 0;
    if (in_fd >= 0) { dup2(in_fd, 0); close(in_fd); }
    if (out_fd >= 0) { dup2(out_fd, 1); close(out_fd); }
    int bi = run_builtin(argv, argc);
    if (bi >= 0 || !strcmp(argv[0], "exit")) _exit(bi < 0 ? 0 : bi);
    execvp(argv[0], argv);
    fprintf(stderr, "vsh: %s: %s\n", argv[0], errno == ENOENT ? "command not found" : strerror(errno));
    _exit(127);
}

/* 找操作符切分 */
static int find_op(char **toks, int ntok, const char **ops) {
    for (int i = 0; i < ntok; i++)
        for (int j = 0; ops[j]; j++)
            if (!strcmp(toks[i], ops[j])) return i;
    return -1;
}

static void reap_jobs(void) {
    for (int i = 0; i < g_njobs; i++)
        if (g_jobs[i].running) {
            int st;
            if (waitpid(g_jobs[i].pid, &st, WNOHANG) == g_jobs[i].pid) g_jobs[i].running = 0;
        }
}

static int exec_pipeline(char **toks, int ntok, int bg) {
    /* # 注释：截掉首个以 # 开头的 token 及其后 */
    for (int i = 0; i < ntok; i++) {
        if (toks[i][0] == '#') {
            if (i == 0) return 0;
            ntok = i;
            break;
        }
    }
    /* 先切 ; && || */
    static const char *seq_ops[] = {";", "&&", "||", NULL};
    int op = find_op(toks, ntok, seq_ops);
    if (op >= 0) {
        int rc = exec_pipeline(toks, op, bg);
        if (op + 1 < ntok) {
            if (!strcmp(toks[op], "&&") && rc == 0) return exec_pipeline(toks + op + 1, ntok - op - 1, bg);
            if (!strcmp(toks[op], "||") && rc != 0) return exec_pipeline(toks + op + 1, ntok - op - 1, bg);
            if (!strcmp(toks[op], ";")) return exec_pipeline(toks + op + 1, ntok - op - 1, bg);
        }
        return rc;
    }
    /* 后台标记 */
    if (ntok > 0 && !strcmp(toks[ntok - 1], "&")) { bg = 1; ntok--; }

    /* 管道切分 */
    int npipes = 0;
    for (int i = 0; i < ntok; i++) if (!strcmp(toks[i], "|")) npipes++;
    if (npipes == 0) {
        if (ntok == 0) return 0;
        /* 内建直接跑（不 fork），除非后台 */
        char *argv[MAXARGS]; int argc = apply_redirs(toks, ntok, argv);
        if (argc < 0) return 2;
        if (argc == 0) return 0;
        if (!strcmp(argv[0], "exit")) exit(g_status);
        int bi = run_builtin(argv, argc);
        if (bi >= 0 && !bg) return bi;
        pid_t p = fork();
        if (p == 0) _exit(run_single(toks, ntok, 0, -1, -1));
        if (bg) {
            if (g_njobs < MAXJOBS) {
                g_jobs[g_njobs].pid = p; g_jobs[g_njobs].running = 1;
                for (int i = 0; i < ntok && i < MAXLINE - 2; i++) {
                    strncat(g_jobs[g_njobs].cmd, toks[i], MAXLINE - 1);
                    strncat(g_jobs[g_njobs].cmd, " ", MAXLINE - 1);
                }
                printf("[%d] %d\n", g_njobs + 1, p); g_njobs++; g_last_bg = p;
            }
            return 0;
        }
        int st; waitpid(p, &st, 0);
        return WIFEXITED(st) ? WEXITSTATUS(st) : (WIFSIGNALED(st) ? 128 + WTERMSIG(st) : 1);
    }
    /* 多段管道 */
    int pids[MAXARGS]; int np = 0;
    int prev_read = -1;
    int seg_start = 0;
    int status = 0;
    for (int i = 0; i <= ntok; i++) {
        if (i == ntok || !strcmp(toks[i], "|")) {
            int pfd[2]; if (i < ntok && pipe(pfd) < 0) { perror("pipe"); return 1; }
            pid_t p = fork();
            if (p == 0) {
                if (prev_read >= 0) { dup2(prev_read, 0); close(prev_read); }
                if (i < ntok) { close(pfd[0]); dup2(pfd[1], 1); close(pfd[1]); }
                _exit(run_single(toks + seg_start, i - seg_start, 0, -1, -1));
            }
            if (prev_read >= 0) close(prev_read);
            if (i < ntok) { close(pfd[1]); prev_read = pfd[0]; }
            pids[np++] = p;
            seg_start = i + 1;
        }
    }
    if (prev_read >= 0) close(prev_read);
    if (bg) { printf("[%d] %d\n", g_njobs + 1, pids[np - 1]); if (g_njobs < MAXJOBS) { g_jobs[g_njobs].pid = pids[np-1]; g_jobs[g_njobs].running = 1; snprintf(g_jobs[g_njobs].cmd, MAXLINE, "(pipeline)"); g_njobs++; g_last_bg = pids[np-1]; } return 0; }
    int st;
    for (int i = 0; i < np; i++) { waitpid(pids[i], &st, 0); if (i == np - 1) status = WIFEXITED(st) ? WEXITSTATUS(st) : 1; }
    return status;
}

/* ---------- 历史 ---------- */
static void hist_add(const char *l) {
    if (!l[0]) return;
    if (g_nhist < 512) g_hist[g_nhist++] = strdup(l);
}

/* ---------- alias ---------- */
#define MAXALIAS 64
static struct { char name[64]; char value[MAXLINE]; } g_alias[MAXALIAS];
static int g_nalias = 0;
static int bi_alias(char **a, int n) {
    if (n == 1) { for (int i = 0; i < g_nalias; i++) printf("alias %s='%s'\n", g_alias[i].name, g_alias[i].value); return 0; }
    for (int i = 1; i < n; i++) {
        char *eq = strchr(a[i], '=');
        if (!eq) { for (int j = 0; j < g_nalias; j++) if (!strcmp(g_alias[j].name, a[i])) printf("alias %s='%s'\n", g_alias[j].name, g_alias[j].value); continue; }
        *eq = 0;
        char *val = eq + 1;
        size_t vl = strlen(val);
        if (vl >= 2 && ((val[0]=='\'' && val[vl-1]=='\'') || (val[0]=='"' && val[vl-1]=='"'))) { val[vl-1]=0; val++; }
        int found = -1;
        for (int j = 0; j < g_nalias; j++) if (!strcmp(g_alias[j].name, a[i])) { found = j; break; }
        if (found >= 0) strncpy(g_alias[found].value, val, MAXLINE-1);
        else if (g_nalias < MAXALIAS) {
            strncpy(g_alias[g_nalias].name, a[i], 63);
            strncpy(g_alias[g_nalias].value, val, MAXLINE-1);
            g_nalias++;
        }
    }
    return 0;
}
static int bi_unalias(char **a, int n) {
    for (int i = 1; i < n; i++)
        for (int j = 0; j < g_nalias; j++)
            if (!strcmp(g_alias[j].name, a[i])) { memmove(&g_alias[j], &g_alias[j+1], (g_nalias-j-1)*sizeof(g_alias[0])); g_nalias--; break; }
    return 0;
}
static char *alias_expand_word(char *w) {
    for (int i = 0; i < g_nalias; i++)
        if (!strcmp(g_alias[i].name, w)) return strdup(g_alias[i].value);
    return NULL;
}

char *hist_get_last(void) { return g_nhist > 1 ? g_hist[g_nhist - 2] : NULL; }

/* ---------- TAB 补全：列出 PATH 命令或目录候选 ---------- */
static int cmpstr(const void *a, const void *b) { return strcmp(*(char**)a, *(char**)b); }
static void try_complete(const char *line) {
    char buf[MAXLINE]; strncpy(buf, line, MAXLINE-1); buf[MAXLINE-1]=0;
    /* 去掉所有 TAB 后的最后一个 token 作为前缀 */
    char *save = NULL; char *toks[MAXARGS]; int n = 0;
    char *p = strtok(buf, " \t\n");
    while (p && n < MAXARGS-1) { toks[n++] = p; p = strtok(NULL, " \t\n"); }
    const char *prefix = n > 0 ? toks[n-1] : "";
    char **cands = NULL; int nc = 0;
    if (strchr(prefix, '/')) {
        /* 路径补全 */
        char dir[MAXLINE]; const char *base;
        const char *sl = strrchr(prefix, '/');
        if (sl) { size_t dl = sl - prefix + 1; memcpy(dir, prefix, dl); dir[dl] = 0; base = sl + 1; }
        else { strcpy(dir, "."); base = prefix; }
        DIR *d = opendir(*dir ? dir : ".");
        if (d) {
            struct dirent *e; int cap = 16; cands = malloc(cap * sizeof(char*));
            while ((e = readdir(d))) {
                if (strncmp(e->d_name, base, strlen(base)) == 0) {
                    if (nc == cap) { cap *= 2; cands = realloc(cands, cap * sizeof(char*)); }
                    cands[nc++] = strdup(e->d_name);
                }
            }
            closedir(d);
        }
    } else {
        /* PATH 命令补全 */
        int cap = 16; cands = malloc(cap * sizeof(char*));
        const char *path = var_get("PATH");
        if (!path || !*path) path = "/bin:/usr/bin";
        char pcopy[MAXLINE]; strncpy(pcopy, path, MAXLINE-1); pcopy[MAXLINE-1]=0;
        for (char *d = strtok(pcopy, ":"); d; d = strtok(NULL, ":")) {
            DIR *dp = opendir(d);
            if (!dp) continue;
            struct dirent *e;
            while ((e = readdir(dp))) {
                if (strncmp(e->d_name, prefix, strlen(prefix)) == 0) {
                    int dup = 0;
                    for (int i = 0; i < nc; i++) if (!strcmp(cands[i], e->d_name)) { dup = 1; break; }
                    if (!dup) {
                        if (nc == cap) { cap *= 2; cands = realloc(cands, cap * sizeof(char*)); }
                        cands[nc++] = strdup(e->d_name);
                    }
                }
            }
            closedir(dp);
        }
    }
    if (nc == 0) printf("\a\n");
    else {
        qsort(cands, nc, sizeof(char*), cmpstr);
        printf("\n");
        for (int i = 0; i < nc; i++) printf("%s  ", cands[i]);
        printf("\n");
    }
    fflush(stdout);
    if (cands) { for (int i = 0; i < nc; i++) free(cands[i]); free(cands); }
}

/* ---------- 主循环 ---------- */
static void repl(void) {
    char line[MAXLINE];
    var_set("PS1", "\033[32mvsh\033[36m>\033[0m ");
    for (;;) {
        reap_jobs();
        printf("\033[32mroot@localhost\033[36m:%s\033[0m# ", g_cwd); fflush(stdout);
        /* 逐字符读取并自行回显（管道无 tty echo；App 端不本地画屏，避免与输出叠行） */
        {
            size_t li = 0;
            int ch;
            while ((ch = getchar()) != EOF && ch != '\n' && ch != '\r') {
                if (ch == '\t') { line[li++] = '\t'; putchar('\t'); fflush(stdout); continue; }
                if (ch == 0x7f || ch == '\b') {
                    /* 按逻辑字符退格：跳过 UTF-8 续字节，按显示宽度擦 */
                    while (li > 0 && ((unsigned char) line[li-1] & 0xC0) == 0x80) li--;
                    if (li > 0) {
                        li--;
                        int w = ((unsigned char) line[li] & 0x80) ? 2 : 1;
                        for (int k = 0; k < w; k++) putchar('\b');
                        for (int k = 0; k < w; k++) putchar(' ');
                        for (int k = 0; k < w; k++) putchar('\b');
                        fflush(stdout);
                    }
                    continue;
                }
                if (ch == 0x03) { printf("^C\n"); fflush(stdout); li = 0; break; }
                if (li < MAXLINE - 1) { line[li++] = (char) ch; putchar(ch); fflush(stdout); }
            }
            if (ch == EOF && li == 0) { printf("\n"); exit(g_status); }
            if (ch == '\n') { putchar('\n'); fflush(stdout); }
            line[li] = 0;
        }
        /* Ctrl+C (0x03)：丢弃本行 */
        if (strchr(line, '\003')) { printf("^C\n"); fflush(stdout); continue; }
        /* 仅行尾 TAB 触发补全；行中 tab 是普通分隔符 */
        {
            size_t ll = strlen(line);
            if (ll && line[ll-1] == '\t') {
                line[--ll] = 0;
                if (ll == 0 || line[ll-1] != '\t') { try_complete(line); continue; }
                /* 连续 tab 也按补全处理 */
                try_complete(line); continue;
            }
        }
        int len = strlen(line);
        while (len && (line[len-1] == '\n' || line[len-1] == '\r')) line[--len] = 0;
        hist_add(line);
        /* !! 历史展开 */
        if (strcmp(line, "!!") == 0) {
            extern char *hist_get_last(void);
            char *last = hist_get_last();
            if (last && *last) { printf("%s\n", last); fflush(stdout); strncpy(line, last, MAXLINE-1); line[MAXLINE-1]=0; }
        }
        int ntok; char **toks = tokenize(line, &ntok);
        if (ntok == 0) { free(toks); continue; }
        /* 变量赋值 A=B */
        if (ntok == 1 && strchr(toks[0], '=') && toks[0][0] != '=') {
            char *eq = strchr(toks[0], '=');
            *eq = 0; var_set(toks[0], eq + 1); free(toks); continue;
        }
        {
            char *ax = alias_expand_word(toks[0]);
            if (ax) {
                char **nt = malloc(sizeof(char*) * (MAXARGS * 4)); int nn = 0;
                char *p = strtok(ax, " \t");
                while (p && nn < MAXARGS * 4 - ntok - 1) { nt[nn++] = strdup(p); p = strtok(NULL, " \t"); }
                for (int i = 1; i < ntok; i++) nt[nn++] = toks[i];
                for (int i = 0; i < ntok; i++) if (i > 0) ; else free(toks[i]);
                free(toks);
                free(ax);
                toks = nt; ntok = nn;
            }
        }
        g_status = exec_pipeline(toks, ntok, 0);
        free(toks);
    }
}

int main(int argc, char **argv) {
    signal(SIGINT, SIG_IGN);
    strcpy(g_cwd, "/");
    var_set("PWD", "/");
    if (argc >= 3 && !strcmp(argv[1], "-c")) {
        int ntok; char **toks = tokenize(argv[2], &ntok);
        g_status = exec_pipeline(toks, ntok, 0);
        return g_status;
    }
    if (argc >= 2 && !strcmp(argv[1], "--version")) { printf("vsh 1.0 (vela shell)\n"); return 0; }
    repl();
    return g_status;
}
