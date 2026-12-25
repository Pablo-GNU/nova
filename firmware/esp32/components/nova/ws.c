#include "nova/ws.h"

#include <stdio.h>
#include <string.h>
#include <wolfssl/wolfcrypt/memory.h>
#include <wolfssl/wolfcrypt/sha.h>
#include <wolfssl/wolfcrypt/hash.h>

#define TEMP DYNAMIC_TYPE_TMP_BUFFER

struct nova_ws_upgrade {
    char request[512];
    size_t request_len;
    char headers[NOVA_WS_HEADERS_MAX + 1];
    size_t headers_len;
    char accept[29];
    char reason[128];
    int status;
    int done;
    int failed;
};

static void base64(const uint8_t *in, size_t len, char *out)
{
    static const char digits[] = "ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    size_t j = 0;
    for (size_t i = 0; i < len; i += 3) {
        unsigned n = (unsigned)in[i] << 16;
        size_t remain = len - i;
        if (remain > 1) {
            n |= (unsigned)in[i + 1] << 8;
        }
        if (remain > 2) {
            n |= in[i + 2];
        }
        out[j++] = digits[(n >> 18) & 63];
        out[j++] = digits[(n >> 12) & 63];
        out[j++] = remain > 1 ? digits[(n >> 6) & 63] : '=';
        out[j++] = remain > 2 ? digits[n & 63] : '=';
    }
    out[j] = '\0';
}

static int ascii_equal(const char *a, const char *b)
{
    while (*a && *b) {
        unsigned char x = (unsigned char)*a++;
        unsigned char y = (unsigned char)*b++;
        if (x >= 'A' && x <= 'Z') {
            x += 'a' - 'A';
        }
        if (y >= 'A' && y <= 'Z') {
            y += 'a' - 'A';
        }
        if (x != y) {
            return 0;
        }
    }
    return *a == *b;
}

static char *trim(char *s)
{
    size_t n;
    while (*s == ' ' || *s == '\t') {
        s++;
    }
    n = strlen(s);
    while (n && (s[n - 1] == ' ' || s[n - 1] == '\t')) {
        s[--n] = '\0';
    }
    return s;
}

static int token(char *s, const char *wanted)
{
    while (s) {
        char *next = strchr(s, ',');
        if (next) {
            *next++ = '\0';
        }
        if (ascii_equal(trim(s), wanted)) {
            return 1;
        }
        s = next;
    }
    return 0;
}

nova_ws_upgrade *nova_ws_upgrade_new(const char *host, const uint8_t nonce[16])
{
    static const char guid[] = "258EAFA5-E914-47DA-95CA-C5AB0DC85B11";
    char key[25];
    char hash_input[61];
    uint8_t digest[WC_SHA_DIGEST_SIZE];
    nova_ws_upgrade *u;
    int n;
    if (!host || !nonce || !*host || strlen(host) > 255) {
        return NULL;
    }
    for (const unsigned char *p = (const unsigned char *)host; *p; p++) {
        if (*p <= 0x20 || *p >= 0x7f) {
            return NULL;
        }
    }
    u = XMALLOC(sizeof(*u), NULL, TEMP);
    if (!u) {
        return NULL;
    }
    memset(u, 0, sizeof(*u));
    base64(nonce, 16, key);
    memcpy(hash_input, key, 24);
    memcpy(hash_input + 24, guid, sizeof(guid) - 1);
    if (wc_ShaHash((const uint8_t *)hash_input, 60, digest) != 0) {
        XFREE(u, NULL, TEMP);
        return NULL;
    }
    base64(digest, sizeof(digest), u->accept);
    n = snprintf(u->request, sizeof(u->request),
        "GET / HTTP/1.1\r\nHost: %s\r\nUpgrade: websocket\r\nConnection: Upgrade\r\n"
        "Sec-WebSocket-Key: %s\r\nSec-WebSocket-Version: 13\r\n\r\n", host, key);
    if (n < 0 || (size_t)n >= sizeof(u->request)) {
        XFREE(u, NULL, TEMP);
        return NULL;
    }
    u->request_len = (size_t)n;
    return u;
}

const uint8_t *nova_ws_upgrade_request(const nova_ws_upgrade *u, size_t *len)
{
    if (!len) {
        return NULL;
    }
    *len = u ? u->request_len : 0;
    return u ? (const uint8_t *)u->request : NULL;
}

static int header_name_valid(const char *s)
{
    static const char extra[] = "!#$%&'*+-.^_`|~";
    if (!*s) {
        return 0;
    }
    for (; *s; s++) {
        unsigned char c = (unsigned char)*s;
        if (!((c >= 'a' && c <= 'z') || (c >= 'A' && c <= 'Z') ||
            (c >= '0' && c <= '9') || strchr(extra, c))) {
            return 0;
        }
    }
    return 1;
}

static int parse_headers(nova_ws_upgrade *u)
{
    char *line = u->headers;
    char *next = strstr(line, "\r\n");
    int upgrade = 0;
    int connection = 0;
    int accept = 0;
    if (!next || strncmp(line, "HTTP/1.1 ", 9) || next - line < 12 ||
        line[9] < '0' || line[9] > '9' || line[10] < '0' || line[10] > '9' ||
        line[11] < '0' || line[11] > '9' || (next - line > 12 && line[12] != ' ')) {
        return -1;
    }
    u->status = (line[9] - '0') * 100 + (line[10] - '0') * 10 + line[11] - '0';
    line = next + 2;
    while (*line) {
        char *colon;
        char *value;
        next = strstr(line, "\r\n");
        if (!next) {
            return -1;
        }
        if (next == line) {
            break;
        }
        *next = '\0';
        colon = strchr(line, ':');
        if (!colon || colon == line) {
            return -1;
        }
        *colon = '\0';
        if (!header_name_valid(line)) {
            return -1;
        }
        value = trim(colon + 1);
        if (ascii_equal(line, "Upgrade")) {
            upgrade |= token(value, "websocket");
        } else if (ascii_equal(line, "Connection")) {
            connection |= token(value, "upgrade");
        } else if (ascii_equal(line, "Sec-WebSocket-Accept")) {
            if (u->status == 101 && (accept || strcmp(value, u->accept))) {
                return -1;
            }
            accept = 1;
        } else if (ascii_equal(line, "x-nova-reason")) {
            if (strlen(value) >= sizeof(u->reason)) {
                return -1;
            }
            memcpy(u->reason, value, strlen(value) + 1);
        }
        line = next + 2;
    }
    if (u->status == 101 && (!upgrade || !connection || !accept)) {
        return -1;
    }
    return 0;
}

int nova_ws_upgrade_feed(nova_ws_upgrade *u, const uint8_t *data, size_t len, size_t *consumed)
{
    if (!u || (!data && len) || !consumed) {
        return -1;
    }
    *consumed = 0;
    if (u->done || u->failed) {
        return -1;
    }
    for (size_t i = 0; i < len; i++) {
        uint8_t c = data[i];
        if (u->headers_len >= NOVA_WS_HEADERS_MAX || c == 0x7f ||
            (c < 0x20 && c != '\t' && c != '\r' && c != '\n') ||
            (c == '\n' && (!u->headers_len || u->headers[u->headers_len - 1] != '\r')) ||
            (u->headers_len && u->headers[u->headers_len - 1] == '\r' && c != '\n')) {
            u->failed = 1;
            return -1;
        }
        u->headers[u->headers_len++] = (char)data[i];
        *consumed = i + 1;
        if (u->headers_len >= 4 &&
            !memcmp(u->headers + u->headers_len - 4, "\r\n\r\n", 4)) {
            u->headers[u->headers_len] = '\0';
            if (parse_headers(u)) {
                u->failed = 1;
                return -1;
            }
            u->done = 1;
            return 1;
        }
    }
    return 0;
}

int nova_ws_upgrade_status(const nova_ws_upgrade *u)
{
    return u && u->done ? u->status : 0;
}

const char *nova_ws_upgrade_reason(const nova_ws_upgrade *u)
{
    return u && u->done ? u->reason : NULL;
}

void nova_ws_upgrade_free(nova_ws_upgrade *u)
{
    XFREE(u, NULL, TEMP);
}

int nova_ws_frame_write(WC_RNG *rng, nova_ws_type type, const uint8_t *data, size_t len,
    uint8_t *out, size_t cap, size_t *written)
{
    uint8_t mask[4];
    size_t pos = 0;
    size_t header_len = len < 126 ? 6 : len <= 65535 ? 8 : 14;
    if (written) {
        *written = 0;
    }
    if (!rng || (!data && len) || !out || !written || len > NOVA_WS_MESSAGE_MAX ||
        (type != NOVA_WS_TEXT && type != NOVA_WS_BINARY && type != NOVA_WS_CLOSE &&
         type != NOVA_WS_PONG) || (type >= NOVA_WS_CLOSE && len > 125) ||
        cap < header_len || len > cap - header_len ||
        wc_RNG_GenerateBlock(rng, mask, sizeof(mask)) != 0) {
        return -1;
    }
    out[pos++] = 0x80 | (uint8_t)type;
    if (len < 126) {
        out[pos++] = 0x80 | (uint8_t)len;
    } else if (len <= 65535) {
        out[pos++] = 0x80 | 126;
        out[pos++] = (uint8_t)(len >> 8);
        out[pos++] = (uint8_t)len;
    } else {
        out[pos++] = 0x80 | 127;
        for (int i = 7; i >= 0; i--) {
            out[pos++] = (uint8_t)((uint64_t)len >> (i * 8));
        }
    }
    memcpy(out + pos, mask, sizeof(mask));
    pos += sizeof(mask);
    for (size_t i = 0; i < len; i++) {
        out[pos + i] = data[i] ^ mask[i % 4];
    }
    *written = pos + len;
    return 0;
}

struct nova_ws_reader {
    size_t keep_limit;
    uint8_t header[10];
    size_t header_len;
    size_t header_need;
    uint64_t frame_len;
    uint64_t frame_pos;
    unsigned opcode;
    int fin;
    int payload;
    int failed;
    unsigned message_type;
    size_t message_len;
    size_t message_cap;
    uint8_t *message_data;
    int skipped;
    int release;
    uint8_t control[125];
    unsigned utf_remaining;
    uint32_t utf_value;
    uint32_t utf_min;
};

static int utf8_byte(nova_ws_reader *r, uint8_t c)
{
    if (!r->utf_remaining) {
        if (c < 0x80) {
            return 0;
        }
        if (c >= 0xc2 && c <= 0xdf) {
            r->utf_remaining = 1;
            r->utf_value = c & 0x1f;
            r->utf_min = 0x80;
        } else if (c >= 0xe0 && c <= 0xef) {
            r->utf_remaining = 2;
            r->utf_value = c & 0x0f;
            r->utf_min = 0x800;
        } else if (c >= 0xf0 && c <= 0xf4) {
            r->utf_remaining = 3;
            r->utf_value = c & 0x07;
            r->utf_min = 0x10000;
        } else {
            return -1;
        }
    } else {
        if ((c & 0xc0) != 0x80) {
            return -1;
        }
        r->utf_value = (r->utf_value << 6) | (c & 0x3f);
        r->utf_remaining--;
        if (!r->utf_remaining && (r->utf_value < r->utf_min || r->utf_value > 0x10ffff ||
                (r->utf_value >= 0xd800 && r->utf_value <= 0xdfff))) {
            return -1;
        }
    }
    return 0;
}

nova_ws_reader *nova_ws_reader_new(size_t keep_limit)
{
    nova_ws_reader *r;
    if (keep_limit > NOVA_WS_MESSAGE_MAX) {
        return NULL;
    }
    r = XMALLOC(sizeof(*r), NULL, TEMP);
    if (r) {
        memset(r, 0, sizeof(*r));
        r->keep_limit = keep_limit;
        r->header_need = 2;
    }
    return r;
}

static int prepare_frame(nova_ws_reader *r)
{
    uint8_t b = r->header[1];
    uint64_t n = b & 0x7f;
    r->fin = (r->header[0] & 0x80) != 0;
    r->opcode = r->header[0] & 0x0f;
    if ((r->header[0] & 0x70) || (b & 0x80) ||
        (r->opcode != 0 && r->opcode != 1 && r->opcode != 2 &&
         r->opcode != 8 && r->opcode != 9 && r->opcode != 10)) {
        return -1;
    }
    if (n == 126 || n == 127) {
        size_t count = n == 126 ? 2 : 8;
        n = 0;
        for (size_t i = 0; i < count; i++) {
            n = (n << 8) | r->header[2 + i];
        }
        if ((count == 2 && n < 126) || (count == 8 && (n <= 65535 || (n >> 63)))) {
            return -1;
        }
    }
    if (r->opcode >= 8) {
        if (!r->fin || n > 125 || (r->opcode == 8 && n == 1)) {
            return -1;
        }
    } else {
        if (r->opcode == 0) {
            if (!r->message_type) {
                return -1;
            }
        } else {
            if (r->message_type) {
                return -1;
            }
            r->message_type = r->opcode;
        }
        if (n > NOVA_WS_MESSAGE_MAX - r->message_len) {
            return -1;
        }
        if (n + r->message_len > r->keep_limit) {
            XFREE(r->message_data, NULL, TEMP);
            r->message_data = NULL;
            r->message_cap = 0;
            r->skipped = 1;
        } else if (!r->skipped && n + r->message_len > r->message_cap) {
            size_t cap = (size_t)n + r->message_len;
            uint8_t *next = XMALLOC(cap, NULL, TEMP);
            if (!next) {
                return NOVA_WS_ERROR_RESOURCE;
            }
            if (r->message_len) {
                memcpy(next, r->message_data, r->message_len);
            }
            XFREE(r->message_data, NULL, TEMP);
            r->message_data = next;
            r->message_cap = cap;
        }
    }
    r->frame_len = n;
    r->frame_pos = 0;
    r->payload = 1;
    return 0;
}

static int valid_close(const nova_ws_reader *r)
{
    nova_ws_reader utf = {0};
    if (r->frame_len < 2) {
        return 1;
    }
    unsigned code = (unsigned)r->control[0] * 256 + r->control[1];
    if (code < 1000 || code >= 5000 || code == 1004 || code == 1005 || code == 1006 ||
        (code >= 1015 && code < 3000)) {
        return 0;
    }
    for (size_t i = 2; i < r->frame_len; i++) {
        if (utf8_byte(&utf, r->control[i])) {
            return 0;
        }
    }
    return utf.utf_remaining == 0;
}

static int finish_frame(nova_ws_reader *r, nova_ws_message *message)
{
    int event = 0;
    if (r->opcode == NOVA_WS_CLOSE && !valid_close(r)) {
        return -1;
    }
    if (r->opcode >= 8) {
        message->type = (nova_ws_type)r->opcode;
        message->data = r->control;
        message->len = (size_t)r->frame_len;
        message->skipped = 0;
        event = 1;
    } else if (r->fin) {
        if (r->message_type == NOVA_WS_TEXT && r->utf_remaining) {
            return -1;
        }
        message->type = (nova_ws_type)r->message_type;
        message->data = r->skipped ? NULL : r->message_data;
        message->len = r->message_len;
        message->skipped = r->skipped;
        r->release = 1;
        event = 1;
    }
    r->header_len = 0;
    r->header_need = 2;
    r->payload = 0;
    return event;
}

int nova_ws_reader_feed(nova_ws_reader *r, const uint8_t *data, size_t len,
    size_t *consumed, nova_ws_message *message)
{
    if (!r || (!data && len) || !consumed || !message) {
        return -1;
    }
    *consumed = 0;
    if (r->failed) {
        return -1;
    }
    if (r->release) {
        XFREE(r->message_data, NULL, TEMP);
        r->message_data = NULL;
        r->message_cap = 0;
        r->message_len = 0;
        r->message_type = 0;
        r->skipped = 0;
        r->release = 0;
    }
    while (*consumed < len) {
        if (!r->payload) {
            r->header[r->header_len++] = data[(*consumed)++];
            if (r->header_len == 2) {
                unsigned n = r->header[1] & 0x7f;
                r->header_need = 2 + (n == 126 ? 2 : n == 127 ? 8 : 0);
            }
            if (r->header_len != r->header_need) {
                continue;
            }
            int rc = prepare_frame(r);
            if (rc) {
                r->failed = 1;
                return rc;
            }
        }
        while (*consumed < len && r->frame_pos < r->frame_len) {
            uint8_t c = data[(*consumed)++];
            if (r->opcode >= 8) {
                r->control[r->frame_pos] = c;
            } else {
                if (r->message_type == NOVA_WS_TEXT && utf8_byte(r, c)) {
                    r->failed = 1;
                    return -1;
                }
                if (!r->skipped) {
                    r->message_data[r->message_len] = c;
                }
                r->message_len++;
            }
            r->frame_pos++;
        }
        if (r->frame_pos == r->frame_len) {
            int ret = finish_frame(r, message);
            if (ret < 0) {
                r->failed = 1;
                return -1;
            }
            if (ret) {
                return ret;
            }
        }
    }
    return 0;
}

void nova_ws_reader_free(nova_ws_reader *r)
{
    if (r) {
        XFREE(r->message_data, NULL, TEMP);
        XFREE(r, NULL, TEMP);
    }
}
