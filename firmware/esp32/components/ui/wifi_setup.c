#include "ui/wifi_setup.h"

#include <stdint.h>
#include <string.h>

static void secret_clear(wifi_setup *s)
{
    volatile char *p = s->password;
    for (size_t i = 0; i < sizeof s->password; i++) p[i] = 0;
    s->password_len = 0;
}

void wifi_setup_wipe(wifi_setup *s)
{
    volatile unsigned char *p = (volatile unsigned char *)s;
    for (size_t i = 0; i < sizeof *s; i++) p[i] = 0;
}

void wifi_setup_init(wifi_setup *s)
{
    wifi_setup_wipe(s);
    s->screen = WIFI_SEARCHING;
}

static wifi_action action(int kind)
{
    wifi_action a;
    memset(&a, 0, sizeof a);
    a.kind = kind;
    return a;
}

wifi_action wifi_setup_start(wifi_setup *s)
{
    secret_clear(s);
    s->show_password = 0;
    s->ssid_len = 0;
    s->count = 0;
    s->scan_count = 0;
    s->saved_attempt = 0;
    s->automatic = 0;
    s->scroll = 0;
    s->down = 0;
    s->screen = WIFI_SEARCHING;
    return action(WIFI_ACT_SCAN);
}

wifi_action wifi_setup_start_allow_close(wifi_setup *s, int allow_close)
{
    s->allow_close = !!allow_close;
    return wifi_setup_start(s);
}

int wifi_setup_scroll_max(const wifi_setup *s)
{
    int n = (int)(s->count + 1) * 56 - 368;
    return n > 0 ? n : 0;
}

static void clamp(wifi_setup *s)
{
    if (s->scroll < 0) s->scroll = 0;
    if (s->scroll > wifi_setup_scroll_max(s)) s->scroll = wifi_setup_scroll_max(s);
}

static void rebuild_rows(wifi_setup *s)
{
    s->count = s->scan_count;
    memcpy(s->aps, s->scan, s->scan_count * sizeof s->aps[0]);
    for (size_t i = 0; i < s->count; i++) {
        s->aps[i].saved = 0;
        s->aps[i].in_range = 1;
        s->aps[i].open_twin = 0;
    }
    for (size_t i = 0; i < s->saved_count; i++) {
        const wifi_saved *v = &s->saved[i];
        int found = 0;
        for (size_t j = 0; j < s->scan_count; j++) {
            wifi_ap *a = &s->aps[j];
            if (a->ssid_len == v->ssid_len && !memcmp(a->ssid, v->ssid, v->ssid_len)) {
                if (v->secured && a->security == WIFI_OPEN) a->open_twin = 1;
                if (a->security == (v->secured ? WIFI_SECURED : WIFI_OPEN)) {
                    a->saved = 1;
                    found = 1;
                }
            }
        }
        if (!found) {
            wifi_ap *a = &s->aps[s->count++];
            memset(a, 0, sizeof *a);
            memcpy(a->ssid, v->ssid, v->ssid_len);
            a->ssid_len = v->ssid_len;
            a->security = v->secured ? WIFI_SECURED : WIFI_OPEN;
            a->saved = 1;
        }
    }
    clamp(s);
}

void wifi_setup_set_saved(wifi_setup *s, const wifi_saved *saved, size_t count)
{
    wifi_saved copy[WIFI_SAVED_LIMIT];
    size_t n = 0;
    for (size_t i = 0; saved && i < count && n < WIFI_SAVED_LIMIT; i++) {
        if (saved[i].ssid_len && saved[i].ssid_len <= 32) copy[n++] = saved[i];
    }
    if (n) memcpy(s->saved, copy, n * sizeof copy[0]);
    s->saved_count = n;
    rebuild_rows(s);
    if (s->screen == WIFI_FORGET) {
        s->screen = WIFI_LIST;
        s->down = 0;
    }
}

void wifi_setup_set_allow_close(wifi_setup *s, int allow)
{
    s->allow_close = !!allow;
}

void wifi_setup_forget_failed(wifi_setup *s)
{
    if (s->screen == WIFI_FORGET) {
        s->screen = WIFI_FORGET_FAILED;
        s->down = 0;
    }
}

void wifi_setup_scan_result(wifi_setup *s, const wifi_ap *aps, size_t count)
{
    if (s->screen != WIFI_SEARCHING && s->screen != WIFI_LIST) return;
    s->down = 0;
    s->count = 0;
    for (size_t i = 0; i < count; i++) {
        const wifi_ap *a = &aps[i];
        size_t j;
        if (!a->ssid_len || a->ssid_len > 32) continue;
        for (j = 0; j < s->count; j++) {
            if (s->aps[j].ssid_len == a->ssid_len && s->aps[j].security == a->security &&
                !memcmp(s->aps[j].ssid, a->ssid, a->ssid_len)) break;
        }
        if (j < s->count) {
            if (a->rssi > s->aps[j].rssi) s->aps[j] = *a;
        } else if (s->count < 32) {
            s->aps[s->count++] = *a;
        } else if (a->rssi > s->aps[s->count - 1].rssi) {
            s->aps[s->count - 1] = *a;
        }
        for (size_t k = 1; k < s->count; k++) {
            wifi_ap v = s->aps[k];
            size_t q = k;
            while (q && s->aps[q - 1].rssi < v.rssi) {
                s->aps[q] = s->aps[q - 1];
                q--;
            }
            s->aps[q] = v;
        }
    }
    s->scan_count = s->count;
    memcpy(s->scan, s->aps, s->count * sizeof s->scan[0]);
    rebuild_rows(s);
    s->screen = WIFI_LIST;
}

void wifi_setup_scan_failed(wifi_setup *s)
{
    if (s->screen == WIFI_SEARCHING) {
        s->scan_count = 0;
        s->scroll = 0;
        rebuild_rows(s);
        s->screen = WIFI_LIST;
        s->down = 0;
    }
}

void wifi_setup_connected(wifi_setup *s)
{
    if (s->screen == WIFI_CONNECTING) {
        secret_clear(s);
        s->show_password = 0;
        s->screen = WIFI_CONNECTED;
        s->down = 0;
    }
}

void wifi_setup_failed(wifi_setup *s, wifi_error e)
{
    if (s->screen == WIFI_CONNECTING && e >= WIFI_BAD_PASSWORD && e <= WIFI_TIMEOUT) {
        s->error = e;
        s->screen = WIFI_ERROR;
        s->down = 0;
    }
}

int wifi_setup_can_confirm(const wifi_setup *s)
{
    if (s->screen == WIFI_NAME) return s->ssid_len > 0 && s->ssid_len <= 32;
    if (s->screen == WIFI_PASSWORD) {
        return s->password_len <= 63 &&
               (s->password_len >= 8 || (!s->secured && s->password_len == 0));
    }
    return 0;
}

int wifi_setup_field_rect(const wifi_setup *s, wifi_rect *r)
{
    if (s->screen != WIFI_NAME && s->screen != WIFI_PASSWORD) return 0;
    *r = (wifi_rect){0, 48, s->screen == WIFI_PASSWORD ? 230 : 320, 48};
    return 1;
}

int wifi_setup_area_rect(const wifi_setup *s, wifi_area area, wifi_rect *r)
{
    (void)s;
    switch (area) {
    case WIFI_AREA_HEADER:
        *r = (wifi_rect){0, 0, 320, 56};
        return 1;
    case WIFI_AREA_LIST:
        *r = (wifi_rect){0, 56, 320, 368};
        return 1;
    case WIFI_AREA_SUBTITLE:
        *r = (wifi_rect){12, 112, 296, 32};
        return 1;
    case WIFI_AREA_NOTE:
        *r = (wifi_rect){12, 156, 296, 32};
        return 1;
    case WIFI_AREA_MESSAGE:
        *r = (wifi_rect){16, 64, 288, 96};
        return 1;
    case WIFI_AREA_ANIMATION:
        *r = (wifi_rect){112, 180, 96, 24};
        return 1;
    default:
        return 0;
    }
}

int wifi_setup_row_rect(const wifi_setup *s, size_t row, wifi_rect *r)
{
    if (s->screen != WIFI_LIST || row > s->count) return 0;
    *r = (wifi_rect){0, 56 + (s->count ? 0 : 56) + (int)row * 56 - s->scroll, 320, 56};
    return 1;
}

int wifi_setup_row_forget_rect(const wifi_setup *s, size_t row, wifi_rect *r)
{
    wifi_rect v;
    if (row >= s->count || !s->aps[row].saved || !wifi_setup_row_rect(s, row, &v)) return 0;
    *r = (wifi_rect){232, v.y + 6, 80, 44};
    return 1;
}

int wifi_setup_button_rect(const wifi_setup *s, wifi_button b, wifi_rect *r)
{
    wifi_rect v = {0, 0, 0, 0};
    int ok = 1;
    switch (b) {
    case WIFI_BUTTON_RESCAN:
        ok = s->screen == WIFI_LIST;
        v = (wifi_rect){0, 424, 320, 56};
        break;
    case WIFI_BUTTON_OTHER:
        if (s->screen != WIFI_LIST) return 0;
        return wifi_setup_row_rect(s, s->count, r);
    case WIFI_BUTTON_SHOW:
        ok = s->screen == WIFI_PASSWORD;
        v = (wifi_rect){230, 48, 90, 48};
        break;
    case WIFI_BUTTON_CANCEL:
        ok = s->screen == WIFI_PASSWORD || s->screen == WIFI_NAME || s->screen == WIFI_FORGET;
        v = s->screen == WIFI_FORGET ? (wifi_rect){0, 248, 160, 56} : (wifi_rect){0, 332, 160, 48};
        break;
    case WIFI_BUTTON_CONFIRM:
        ok = s->screen == WIFI_PASSWORD || s->screen == WIFI_NAME;
        v = (wifi_rect){160, 332, 160, 48};
        break;
    case WIFI_BUTTON_RETRY:
        ok = s->screen == WIFI_ERROR;
        v = (wifi_rect){0, 180, 320, 56};
        break;
    case WIFI_BUTTON_CHOOSE:
        ok = s->screen == WIFI_ERROR;
        v = (wifi_rect){0, 248, 320, 56};
        break;
    case WIFI_BUTTON_CLOSE:
        ok = s->screen == WIFI_LIST && s->allow_close;
        v = (wifi_rect){0, 0, 88, 56};
        break;
    case WIFI_BUTTON_FORGET:
        ok = s->screen == WIFI_FORGET;
        v = (wifi_rect){160, 248, 160, 56};
        break;
    case WIFI_BUTTON_OTHER_NETWORK:
        ok = s->screen == WIFI_CONNECTING && s->automatic;
        v = (wifi_rect){0, 400, 320, 56};
        break;
    case WIFI_BUTTON_CONTINUE:
        ok = s->screen == WIFI_CONNECTED || s->screen == WIFI_FORGET_FAILED;
        v = (wifi_rect){0, 200, 320, 56};
        break;
    default: return 0;
    }
    if (ok) *r = v;
    return ok;
}

enum {
    PAGE_LOWER, PAGE_UPPER, PAGE_SYMBOLS, PAGE_MORE, PAGE_ACCENT, PAGE_ACCENT_UPPER, PAGE_COUNT
};

static const char *const pages[PAGE_COUNT] = {
    "qwertyuiop" "asdfghjklñ" "zxcvbnm",
    "QWERTYUIOP" "ASDFGHJKLÑ" "ZXCVBNM",
    "1234567890" "@#€_&-+()/" "*\"':;!?",
    "[]{}<>^%=\\" "~`|$¿¡,.·°" "ªº«»…•´",
    "áéíóúüç·ªº" "àèòìùâêôãõ" "äëïöûîœ",
    "ÁÉÍÓÚÜÇ·ªº" "ÀÈÒÌÙÂÊÔÃÕ" "ÄËÏÖÛÎŒ",
};

static size_t utf8_at(const char *s, size_t index, char out[5])
{
    while (index && *s) {
        s++;
        while (((unsigned char)*s & 0xc0) == 0x80) {
            s++;
        }
        index--;
    }
    if (!*s) {
        return 0;
    }
    size_t n = 1;
    while (((unsigned char)s[n] & 0xc0) == 0x80 && n < 4) {
        n++;
    }
    memcpy(out, s, n);
    out[n] = 0;
    return n;
}

size_t wifi_setup_key_count(const wifi_setup *s)
{
    return s->screen == WIFI_NAME || s->screen == WIFI_PASSWORD ? 32 : 0;
}

int wifi_setup_key_at(const wifi_setup *s, size_t i, wifi_key *k)
{
    if (i >= wifi_setup_key_count(s) || s->page >= PAGE_COUNT) {
        return 0;
    }
    memset(k, 0, sizeof *k);
    if (i < 10) {
        k->rect = (wifi_rect){(int)i * 32, 134, 32, 48};
    } else if (i < 20) {
        k->rect = (wifi_rect){(int)(i - 10) * 32, 182, 32, 48};
    } else if (i == 20) {
        k->rect = (wifi_rect){0, 230, 32, 48};
        k->kind = WIFI_KEY_SHIFT;
        k->page = s->page ^ 1u;
        return 1;
    } else if (i < 28) {
        k->rect = (wifi_rect){32 + (int)(i - 21) * 32, 230, 32, 48};
    } else if (i == 28) {
        k->rect = (wifi_rect){256, 230, 64, 48};
        k->kind = WIFI_KEY_DELETE;
        return 1;
    } else if (i == 29) {
        k->rect = (wifi_rect){0, 278, 64, 48};
        k->kind = WIFI_KEY_MODE;
        k->page = s->page < PAGE_SYMBOLS ? PAGE_SYMBOLS : s->letter_page;
        return 1;
    } else if (i == 30) {
        k->rect = (wifi_rect){64, 278, 192, 48};
        k->kind = WIFI_KEY_SPACE;
        memcpy(k->text, " ", 2);
        return 1;
    } else {
        k->rect = (wifi_rect){256, 278, 64, 48};
        if (s->page == PAGE_SYMBOLS || s->page == PAGE_MORE) {
            k->kind = WIFI_KEY_CHAR;
            memcpy(k->text, ".", 2);
        } else {
            k->kind = WIFI_KEY_EXTRA;
            k->page = s->page >= PAGE_ACCENT ? s->letter_page : PAGE_ACCENT + s->page;
        }
        return 1;
    }
    k->kind = WIFI_KEY_CHAR;
    return utf8_at(pages[s->page], i < 20 ? i : i - 1, k->text) != 0;
}

static int inside(wifi_rect r, int x, int y)
{
    return (int64_t)x >= r.x && (int64_t)y >= r.y &&
           (int64_t)x < (int64_t)r.x + r.w && (int64_t)y < (int64_t)r.y + r.h;
}

static int hit(const wifi_setup *s, int x, int y)
{
    wifi_rect r;
    wifi_key k;
    if (s->screen == WIFI_LIST && x >= 0 && x < 320 && y >= 56 && y < 424) {
        if (!s->count) return y >= 112 && y < 168 ? 100 : 0;
        int row = (y - 56 + s->scroll) / 56;
        if (row <= (int)s->count) {
            if (wifi_setup_row_forget_rect(s, (size_t)row, &r) && inside(r, x, y)) return 300 + row;
            return 100 + row;
        }
    }
    for (int b = 0; b <= WIFI_BUTTON_OTHER_NETWORK; b++) {
        if (b != WIFI_BUTTON_OTHER && wifi_setup_button_rect(s, (wifi_button)b, &r) &&
            inside(r, x, y)) return 1 + b;
    }
    for (size_t i = 0; i < wifi_setup_key_count(s); i++) {
        if (wifi_setup_key_at(s, i, &k) && inside(k.rect, x, y)) return 200 + (int)i;
    }
    return 0;
}

int wifi_setup_button_pressed(const wifi_setup *s, wifi_button b)
{
    if (b == WIFI_BUTTON_OTHER) return wifi_setup_row_pressed(s, s->count);
    return s->down && s->pressed == 1 + (int)b;
}

int wifi_setup_key_pressed(const wifi_setup *s, size_t i)
{
    return s->down && s->pressed == 200 + (int)i;
}

int wifi_setup_row_pressed(const wifi_setup *s, size_t i)
{
    return s->down && !s->dragged && s->pressed == 100 + (int)i;
}

int wifi_setup_row_forget_pressed(const wifi_setup *s, size_t row)
{
    return s->down && !s->dragged && s->pressed == 300 + (int)row;
}

static void connect_saved(wifi_setup *s, wifi_action *out)
{
    *out = action(WIFI_ACT_CONNECT_SAVED);
    out->ssid_len = s->ssid_len;
    memcpy(out->ssid, s->ssid, s->ssid_len);
    s->saved_attempt = 1;
    s->automatic = 0;
    s->screen = WIFI_CONNECTING;
}

static void connect(wifi_setup *s, wifi_action *out)
{
    *out = action(WIFI_ACT_CONNECT);
    out->ssid_len = s->ssid_len;
    memcpy(out->ssid, s->ssid, s->ssid_len);
    memcpy(out->password, s->password, sizeof out->password);
    s->saved_attempt = 0;
    s->automatic = 0;
    s->screen = WIFI_CONNECTING;
}

static void use_key(wifi_setup *s, size_t index)
{
    wifi_key k;
    if (!wifi_setup_key_at(s, index, &k)) {
        return;
    }
    if (k.kind == WIFI_KEY_SHIFT) {
        if (s->page == PAGE_UPPER && !s->caps_lock) {
            s->caps_lock = 1;
            s->letter_page = PAGE_UPPER;
        } else if (s->page == PAGE_UPPER) {
            s->caps_lock = 0;
            s->letter_page = PAGE_LOWER;
            s->page = PAGE_LOWER;
        } else {
            s->page = k.page;
        }
    } else if (k.kind == WIFI_KEY_MODE || k.kind == WIFI_KEY_EXTRA) {
        s->page = k.page;
    } else if (k.kind == WIFI_KEY_DELETE) {
        uint8_t *data = s->screen == WIFI_NAME ? s->ssid : (uint8_t *)s->password;
        uint8_t *len = s->screen == WIFI_NAME ? &s->ssid_len : &s->password_len;
        if (*len) {
            do {
                (*len)--;
                uint8_t b = data[*len];
                data[*len] = 0;
                if ((b & 0xc0) != 0x80) {
                    break;
                }
            } while (*len);
        }
    } else {
        uint8_t *data = s->screen == WIFI_NAME ? s->ssid : (uint8_t *)s->password;
        uint8_t *len = s->screen == WIFI_NAME ? &s->ssid_len : &s->password_len;
        size_t limit = s->screen == WIFI_NAME ? 32 : 63;
        size_t n = strlen(k.text);
        if (*len + n <= limit) {
            memcpy(data + *len, k.text, n);
            *len += (uint8_t)n;
            if (s->screen == WIFI_PASSWORD) {
                data[*len] = 0;
            }
            if (k.kind == WIFI_KEY_CHAR && s->page >= PAGE_ACCENT) {
                s->page = s->letter_page;
            } else if (k.kind == WIFI_KEY_CHAR && s->page == PAGE_UPPER && !s->caps_lock) {
                s->page = PAGE_LOWER;
            }
        }
    }
}

static void choose_row(wifi_setup *s, size_t row, wifi_action *out)
{
    if (row == s->count) {
        secret_clear(s);
        s->show_password = 0;
        memset(s->ssid, 0, sizeof s->ssid);
        s->ssid_len = 0;
        s->secured = 0;
        s->page = 0;
        s->caps_lock = 0;
        s->letter_page = 0;
        s->screen = WIFI_NAME;
    } else if (row < s->count && s->aps[row].security != WIFI_UNSUPPORTED &&
               !s->aps[row].open_twin) {
        secret_clear(s);
        s->show_password = 0;
        s->ssid_len = s->aps[row].ssid_len;
        memcpy(s->ssid, s->aps[row].ssid, s->ssid_len);
        s->secured = s->aps[row].security == WIFI_SECURED;
        s->page = 0;
        s->caps_lock = 0;
        s->letter_page = 0;
        if (s->aps[row].saved) connect_saved(s, out);
        else if (s->secured) s->screen = WIFI_PASSWORD;
        else connect(s, out);
    }
}

void wifi_setup_touch(wifi_setup *s, wifi_touch_phase phase, int x, int y, wifi_action *out)
{
    *out = action(WIFI_ACT_NONE);
    if (phase == WIFI_DOWN) {
        s->down = 1;
        s->dragged = 0;
        s->down_x = x;
        s->down_y = y;
        s->last_y = y;
        s->pressed = hit(s, x, y);
        return;
    }
    if (!s->down) return;
    int64_t dx = (int64_t)x - s->down_x;
    int64_t dy = (int64_t)y - s->down_y;
    int row_press = s->screen == WIFI_LIST &&
        ((s->pressed >= 100 && s->pressed < 200) || (s->pressed >= 300 && s->pressed < 400));
    if (row_press && (dx > 10 || dx < -10 || dy > 10 || dy < -10)) s->dragged = 1;
    if (row_press && s->dragged) {
        int64_t v = (int64_t)s->scroll + s->last_y - (int64_t)y;
        s->scroll = v < 0 ? 0 : v > wifi_setup_scroll_max(s) ? wifi_setup_scroll_max(s) : (int)v;
    }
    s->last_y = y;
    if (phase != WIFI_UP) return;
    s->down = 0;
    int h = hit(s, x, y);
    if (s->dragged || h != s->pressed || !h) return;
    if (h >= 300) {
        size_t row = (size_t)(h - 300);
        if (row < s->count && s->aps[row].saved) {
            secret_clear(s);
            s->ssid_len = s->aps[row].ssid_len;
            memcpy(s->ssid, s->aps[row].ssid, s->ssid_len);
            s->screen = WIFI_FORGET;
        }
        return;
    }
    if (h >= 200) {
        use_key(s, (size_t)(h - 200));
        return;
    }
    if (h >= 100) {
        choose_row(s, (size_t)(h - 100), out);
        return;
    }
    switch (h - 1) {
    case WIFI_BUTTON_CANCEL:
        if (s->screen == WIFI_FORGET) { s->screen = WIFI_LIST; break; }
        /* fall through */
    case WIFI_BUTTON_RESCAN:
    case WIFI_BUTTON_CHOOSE:
        *out = wifi_setup_start(s);
        break;
    case WIFI_BUTTON_SHOW:
        s->show_password = !s->show_password;
        break;
    case WIFI_BUTTON_CONFIRM:
        if (wifi_setup_can_confirm(s)) {
            if (s->screen == WIFI_NAME) {
                s->page = 0;
                s->caps_lock = 0;
                s->letter_page = 0;
                s->screen = WIFI_PASSWORD;
            } else {
                connect(s, out);
            }
        }
        break;
    case WIFI_BUTTON_RETRY:
        if (s->saved_attempt && s->error != WIFI_BAD_PASSWORD) connect_saved(s, out);
        else if (s->saved_attempt) { secret_clear(s); s->show_password = 0; s->screen = WIFI_PASSWORD; }
        else if (s->secured || s->password_len) s->screen = WIFI_PASSWORD;
        else connect(s, out);
        break;
    case WIFI_BUTTON_FORGET:
        *out = action(WIFI_ACT_FORGET);
        out->ssid_len = s->ssid_len;
        memcpy(out->ssid, s->ssid, s->ssid_len);
        break;
    case WIFI_BUTTON_OTHER_NETWORK:
        *out = action(WIFI_ACT_OPEN_SETUP);
        break;
    case WIFI_BUTTON_CONTINUE:
        if (s->screen == WIFI_FORGET_FAILED) { s->screen = WIFI_LIST; break; }
        /* fall through */
    case WIFI_BUTTON_CLOSE:
        *out = action(WIFI_ACT_CLOSE);
        break;
    default: break;
    }
}
