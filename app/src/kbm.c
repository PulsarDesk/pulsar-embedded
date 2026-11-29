/* kbm.c - see kbm.h. Record layouts: docs/spec/ps5-app-native.md 6.6. GPL-3.0-or-later. */
#include "kbm.h"

#include <stdio.h>
#include <string.h>

#include "log.h"
#include "sce.h"

/* Every signed-in user's devices (at most four users): the virtual keyboard and mouse a remote Pulsar client makes
 * belong to the user in front, who need not be the one who started the app. */
enum { USERS = 4, KB_INDICES = 12, MOUSE_INDICES = 8, KB_SLOTS = USERS * KB_INDICES, MOUSE_SLOTS = USERS * MOUSE_INDICES,
       KB_RECORD = 96, MOUSE_RECORD = 40 };

static int32_t user = -1;
static int ready_kb, ready_mouse;
static int32_t kb[KB_SLOTS], mouse[MOUSE_SLOTS];
/* The index each handle was opened at, and for which user, so that a later try opens only the others. */
static int kb_at[KB_SLOTS], mouse_at[MOUSE_SLOTS];
static int32_t kb_user[KB_SLOTS], mouse_user[MOUSE_SLOTS];
static int kbs, mice;
/* A keyboard or mouse record that said "connected" was logged once per handle. */
static uint8_t kb_live[KB_SLOTS], mouse_live[MOUSE_SLOTS];
static uint64_t next_open_us;
/* Per handle since the last summary: records read, and how many said "connected" (a 10 s log line while any
 * handle reads something, to see which user and index a keyboard really arrives at). */
static uint32_t kb_reads[KB_SLOTS], kb_conn[KB_SLOTS];
static uint64_t next_summary_us;
/* Keys held now, as HID usages (a bit per usage). */
static uint8_t held[32];
static uint32_t mouse_held;

void kbm_start(int32_t user_id)
{
    user = user_id;
    const int kb_mod = sceSysmoduleLoadModule(0x0106);
    const int mouse_mod = sceSysmoduleLoadModule(0x00a9);
    ready_kb = kb_mod == 0 && sceKeyboardInit() >= 0;
    ready_mouse = mouse_mod == 0 && sceMouseInit() >= 0;
    log_line("kbm: keyboard module 0x%08x (%s), mouse module 0x%08x (%s)", (unsigned)kb_mod, ready_kb ? "ready" : "off",
             (unsigned)mouse_mod, ready_mouse ? "ready" : "off");
}

static int held_at(const int *at, const int32_t *who, int n, int32_t u, int index)
{
    for (int i = 0; i < n; ++i)
        if (at[i] == index && who[i] == u) return 1;
    return 0;
}

/* The signed-in users (the app's own user when the list cannot be read). */
static int users_now(int32_t out[USERS])
{
    int32_t list[4] = {-1, -1, -1, -1};
    int n = 0;
    if (sceUserServiceGetLoginUserIdList(list) == 0)
        for (int i = 0; i < 4; ++i)
            if (list[i] != -1 && list[i] != 0) out[n++] = list[i];
    if (n == 0 && user != -1) out[n++] = user;
    return n;
}

/* Every second: the indices not open yet. A keyboard or mouse that comes later (plugged in, or the virtual one a
 * remote Pulsar client makes) shows up at an index that did not open before. */
static void try_open(void)
{
    const uint64_t now = now_us();
    if (now < next_open_us) return;
    next_open_us = now + 1000000u;
    uint8_t param[8] = {0};
    int32_t who[USERS];
    const int users = users_now(who);
    if (ready_kb && kbs < KB_SLOTS) {
        const int before = kbs;
        for (int u = 0; u < users; ++u)
            for (int i = 0; i < KB_INDICES && kbs < KB_SLOTS; ++i) {
                if (held_at(kb_at, kb_user, kbs, who[u], i)) continue;
                const int32_t h = sceKeyboardOpen(who[u], 0, i, param);
                if (h >= 0) {
                    kb_at[kbs] = i;
                    kb_user[kbs] = who[u];
                    kb_live[kbs] = 0;
                    kb[kbs++] = h;
                }
            }
        if (kbs != before) log_line("kbm: %d keyboard(s) open for %d user(s)", kbs, users);
    }
    if (ready_mouse && mice < MOUSE_SLOTS) {
        const int before = mice;
        for (int u = 0; u < users; ++u)
            for (int i = 0; i < MOUSE_INDICES && mice < MOUSE_SLOTS; ++i) {
                if (held_at(mouse_at, mouse_user, mice, who[u], i)) continue;
                const int32_t h = sceMouseOpen(who[u], 0, i, param);
                if (h >= 0) {
                    mouse_at[mice] = i;
                    mouse_user[mice] = who[u];
                    mouse_live[mice] = 0;
                    mouse[mice++] = h;
                }
            }
        if (mice != before) log_line("kbm: %d mouse/mice open for %d user(s)", mice, users);
    }
}

/* The first records are logged raw (layout checks on new firmware). */
static void dump(const char *what, const uint8_t *r, int len)
{
    static int dumped;
    if (dumped >= 16) return;
    ++dumped;
    char hex[3 * 64 + 1];
    int n = len < 64 ? len : 64;
    for (int i = 0; i < n; ++i) {
        static const char d[] = "0123456789abcdef";
        hex[i * 3] = d[r[i] >> 4];
        hex[i * 3 + 1] = d[r[i] & 15];
        hex[i * 3 + 2] = ' ';
    }
    hex[n * 3] = 0;
    log_line("kbm: %s record %s", what, hex);
}

static int is_held(int usage) { return held[usage >> 3] >> (usage & 7) & 1; }

static void set_key(kbm_events_t *out, int usage, int down)
{
    if (is_held(usage) == down) return;
    if (down)
        held[usage >> 3] |= (uint8_t)(1u << (usage & 7));
    else
        held[usage >> 3] &= (uint8_t)~(1u << (usage & 7));
    if (out->keys < (int)sizeof out->key) {
        out->key[out->keys] = (uint8_t)usage;
        out->down[out->keys] = (uint8_t)down;
        ++out->keys;
    }
}

/* One keyboard state: everything in it is down, everything else up. A disconnected or intercepted record
 * releases everything (spec 6.6). */
static void apply_keyboard(kbm_events_t *out, const uint8_t *r)
{
    uint8_t now[32] = {0};
    /* 13.60: the byte at 0x08 (the spec's "intercepted") is 1 in every record of a working keyboard, the
     * virtual one a remote client makes included; only "connected" decides. */
    const int usable = r[0x10] != 0;
    if (usable) {
        uint32_t mods;
        memcpy(&mods, r + 0x1C, 4);
        for (int b = 0; b < 8; ++b)
            if (mods >> b & 1) now[(224 + b) >> 3] |= (uint8_t)(1u << ((224 + b) & 7));
        int32_t length;
        memcpy(&length, r + 0x14, 4);
        if (length < 0 || length > 16) length = 16;
        for (int i = 0; i < length; ++i) {
            uint16_t k;
            memcpy(&k, r + 0x20 + i * 2, 2);
            if (k > 3 && k < 256) now[k >> 3] |= (uint8_t)(1u << (k & 7));
        }
    }
    for (int u = 4; u < 256; ++u) {
        const int d = now[u >> 3] >> (u & 7) & 1;
        if (d != is_held(u)) set_key(out, u, d);
    }
}

void kbm_poll(kbm_events_t *out)
{
    memset(out, 0, sizeof *out);
    out->buttons = mouse_held;
    if (!ready_kb && !ready_mouse) return;
    try_open();
    if (now_us() >= next_summary_us) {
        next_summary_us = now_us() + 10000000u;
        char line[512];
        int at = 0, any = 0;
        for (int i = 0; i < kbs && at < 440; ++i) {
            any |= kb_conn[i] != 0;
            at += snprintf(line + at, sizeof line - (size_t)at, " [%x/%d %u/%u]", (unsigned)kb_user[i], kb_at[i], kb_reads[i], kb_conn[i]);
            kb_reads[i] = kb_conn[i] = 0;
        }
        if (kbs && any) log_line("kbm: keyboards user/index reads/connected:%s", line);
    }
    static uint8_t records[64 * KB_RECORD];
    for (int i = 0; i < kbs; ++i) {
        const int n = sceKeyboardRead(kb[i], records, 16);
        if (n < 0) {
            /* Unplugged: release what it held, open again later. */
            static const uint8_t none[KB_RECORD];
            apply_keyboard(out, none);
            sceKeyboardClose(kb[i]);
            --kbs;
            kb[i] = kb[kbs];
            kb_at[i] = kb_at[kbs];
            kb_user[i] = kb_user[kbs];
            kb_live[i] = kb_live[kbs];
            --i;
            continue;
        }
        kb_reads[i] += (uint32_t)n;
        for (int r = 0; r < n; ++r) {
            const uint8_t *rec = records + r * KB_RECORD;
            if (rec[0x10]) ++kb_conn[i];
            /* An index with no keyboard behind it reads "not connected" all the time: that is no release of the
             * keys another index holds. Only a keyboard that was there and goes away releases them. */
            if (!rec[0x10]) {
                if (kb_live[i]) {
                    kb_live[i] = 0;
                    log_line("kbm: keyboard at index %d gone", kb_at[i]);
                    apply_keyboard(out, rec);
                }
                continue;
            }
            if (!kb_live[i]) {
                kb_live[i] = 1;
                log_line("kbm: keyboard at index %d connected", kb_at[i]);
            }
            dump("keyboard", rec, KB_RECORD);
            apply_keyboard(out, rec);
        }
    }
    for (int i = 0; i < mice; ++i) {
        const int n = sceMouseRead(mouse[i], records, 64);
        if (n < 0) {
            sceMouseClose(mouse[i]);
            --mice;
            mouse[i] = mouse[mice];
            mouse_at[i] = mouse_at[mice];
            mouse_user[i] = mouse_user[mice];
            mouse_live[i] = mouse_live[mice];
            --i;
            if (mouse_held) out->mouse_changed = 1;
            mouse_held = 0;
            continue;
        }
        for (int r = 0; r < n; ++r) {
            const uint8_t *m = records + r * MOUSE_RECORD;
            /* As for the keyboard: an empty index does not release the buttons of the mouse that is there. */
            if (!m[0x08]) {
                if (mouse_live[i]) {
                    mouse_live[i] = 0;
                    log_line("kbm: mouse at index %d gone", mouse_at[i]);
                    if (mouse_held) out->mouse_changed = 1;
                    mouse_held = 0;
                }
                continue;
            }
            dump("mouse", m, MOUSE_RECORD);
            if (!mouse_live[i]) {
                mouse_live[i] = 1;
                log_line("kbm: mouse at index %d connected", mouse_at[i]);
            }
            uint32_t buttons;
            int32_t x, y, wheel;
            memcpy(&buttons, m + 0x0C, 4);
            memcpy(&x, m + 0x10, 4);
            memcpy(&y, m + 0x14, 4);
            memcpy(&wheel, m + 0x18, 4);
            const int usable = m[0x08] && !(buttons & 0x80000000u);
            const uint32_t b = usable ? buttons & 0x1f : 0;
            if (usable) {
                out->dx += x;
                out->dy += y;
                out->wheel += wheel;
            }
            if (b != mouse_held || (usable && (x || y || wheel))) out->mouse_changed = 1;
            mouse_held = b;
        }
    }
    out->buttons = mouse_held;
}
