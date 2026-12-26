#include "nova/proto.h"
#include <limits.h>
#include <string.h>

typedef struct { char *out; size_t cap, len; int error; } writer_t;
static void put(writer_t *w, char c) {
    if (w->error) return;
    if (w->len >= w->cap || w->len >= INT_MAX) { w->error = 1; return; }
    w->out[w->len++] = c;
}
static void raw(writer_t *w, const char *s) { while (*s && !w->error) put(w, *s++); }
static void number(writer_t *w, uint64_t n) {
    char digits[20]; size_t i = 0;
    do { digits[i++] = (char)('0' + n % 10); n /= 10; } while (n);
    while (i) put(w, digits[--i]);
}
/* Check a scalar before copying it. Lookahead stops at the string terminator. */
static size_t utf8(const unsigned char *p) {
    unsigned char a = p[0], b, c, d;
    if (a < 0x80) return 1;
    if (a < 0xC2 || a > 0xF4) return 0;
    b = p[1]; if (b < 0x80 || b > 0xBF) return 0;
    if (a < 0xE0) return 2;
    if ((a == 0xE0 && b < 0xA0) || (a == 0xED && b >= 0xA0) ||
        (a == 0xF0 && b < 0x90) || (a == 0xF4 && b >= 0x90)) return 0;
    c = p[2]; if (c < 0x80 || c > 0xBF) return 0;
    if (a < 0xF0) return 3;
    d = p[3]; return d >= 0x80 && d <= 0xBF ? 4 : 0;
}
static void string(writer_t *w, const char *s) {
    static const char hex[] = "0123456789abcdef";
    if (!s) { w->error = 1; return; }
    const unsigned char *p = (const unsigned char *)s;
    put(w, '"');
    while (*p && !w->error) {
        unsigned char c = *p;
        if (c == '"' || c == '\\') { put(w, '\\'); put(w, (char)c); ++p; }
        else if (c == '\n' || c == '\t') { put(w, '\\'); put(w, c == '\n' ? 'n' : 't'); ++p; }
        else if (c < 0x20) { raw(w, "\\u00"); put(w, hex[c >> 4]); put(w, hex[c & 15]); ++p; }
        else { size_t n = utf8(p); if (!n) { w->error = 1; break; } while (n--) put(w, (char)*p++); }
    }
    put(w, '"');
}
int nova_ulid(char out[27], uint64_t now_ms, const uint8_t random[10]) {
    static const char alphabet[] = "0123456789ABCDEFGHJKMNPQRSTVWXYZ";
    uint8_t bytes[16];
    if (!out || !random || now_ms > UINT64_C(0xffffffffffff)) return -1;
    for (size_t i = 0; i < 6; ++i) bytes[i] = (uint8_t)(now_ms >> (40 - 8 * i));
    memcpy(bytes + 6, random, 10);
    for (size_t i = 0; i < 26; ++i) {
        unsigned value = 0;
        for (size_t j = 0; j < 5; ++j) {
            size_t bit = i * 5 + j;
            value <<= 1;
            if (bit >= 2) { bit -= 2; value |= (bytes[bit / 8] >> (7 - bit % 8)) & 1u; }
        }
        out[i] = alphabet[value];
    }
    out[26] = '\0'; return 0;
}
static int begin(writer_t *w, char *out, size_t cap, const nova_env_t *e, const char *type) {
    char id[27];
    if (!w || !out || !e || !e->node || nova_ulid(id, e->now_ms, e->random)) return -1;
    *w = (writer_t){out, cap, 0, 0};
    raw(w, "{\"v\":1,\"id\":"); string(w, id);
    raw(w, ",\"node\":"); string(w, e->node);
    raw(w, ",\"ref\":"); if (e->ref) string(w, e->ref); else raw(w, "null");
    raw(w, ",\"type\":"); string(w, type); raw(w, ",\"payload\":{");
    return 0;
}
static int end(writer_t *w) {
    raw(w, "}}");
    if (w->error || w->len >= w->cap) return -1;
    w->out[w->len] = '\0'; return (int)w->len;
}
int nova_build_trust_update_result(char *out, size_t cap, const nova_env_t *e,
    const char *fingerprint, bool ok, const char *reason)
{
    writer_t writer;
    if (!fingerprint || strlen(fingerprint) != 96 ||
        (reason && strcmp(reason, "invalid") && strcmp(reason, "storage"))) {
        return -1;
    }
    for (size_t i = 0; i < 96; i++) {
        char c = fingerprint[i];
        if (!((c >= '0' && c <= '9') || (c >= 'a' && c <= 'f'))) {
            return -1;
        }
    }
    if (begin(&writer, out, cap, e, "trust.update.result")) {
        return -1;
    }
    raw(&writer, "\"fingerprint\":");
    string(&writer, fingerprint);
    raw(&writer, ok ? ",\"ok\":true" : ",\"ok\":false");
    if (reason) {
        raw(&writer, ",\"reason\":");
        string(&writer, reason);
    }
    return end(&writer);
}

int nova_build_cert_renew(char *out, size_t cap, const nova_env_t *e, const uint8_t *csr,
    size_t csr_len, const char *nonce)
{
    static const char hex[] = "0123456789abcdef";
    writer_t w;
    if ((!csr && csr_len) || !nonce || begin(&w, out, cap, e, "cert.renew")) {
        return -1;
    }
    raw(&w, "\"csr\":\"");
    for (size_t i = 0; i < csr_len && !w.error; i++) {
        put(&w, hex[csr[i] >> 4]);
        put(&w, hex[csr[i] & 15]);
    }
    raw(&w, "\",\"nonce\":");
    string(&w, nonce);
    return end(&w);
}

int nova_build_hello(char *out, size_t cap, const nova_env_t *e, const char *version, int minor) {
    writer_t w;
    if (minor < 0 || !version || begin(&w, out, cap, e, "hello")) return -1;
    raw(&w, "\"node_id\":"); string(&w, e->node);
    raw(&w, ",\"client_version\":"); string(&w, version);
    raw(&w, ",\"protocol_version\":1,\"protocol_minor\":"); number(&w, (unsigned)minor);
    raw(&w, ",\"os\":\"esp32\",\"child_nodes\":[],\"app\":\"control\",\"capabilities\":{\"audio_out\":{\"codecs\":[\"pcm16\"],\"sample_rates\":[16000],\"channels\":1},\"screen\":{\"width\":320,\"height\":480,\"color\":\"rgb\",\"fps_max\":0}}");
    /* The final brace above closes capabilities, not payload. */
    return end(&w);
}
int nova_build_heartbeat(char *out, size_t cap, const nova_env_t *e, uint64_t timestamp) {
    writer_t w; if (begin(&w, out, cap, e, "heartbeat")) return -1;
    raw(&w, "\"timestamp_ms\":"); number(&w, timestamp); return end(&w);
}
int nova_build_quiet_get(char *out, size_t cap, const nova_env_t *env)
{
    writer_t writer;
    if (begin(&writer, out, cap, env, "control.quiet.get")) {
        return -1;
    }
    return end(&writer);
}

int nova_build_quiet_set(char *out, size_t cap, const nova_env_t *env, bool on)
{
    writer_t writer;
    if (begin(&writer, out, cap, env, "control.quiet.set_manual")) {
        return -1;
    }
    raw(&writer, "\"targets\":[{\"device\":");
    string(&writer, env->node);
    raw(&writer, on ? "}],\"on\":true" : "}],\"on\":false");
    return end(&writer);
}

int nova_build_style_get(char *out, size_t cap, const nova_env_t *env)
{
    writer_t writer;
    if (begin(&writer, out, cap, env, "control.style.get")) {
        return -1;
    }
    return end(&writer);
}

int nova_build_style_set(char *out, size_t cap, const nova_env_t *env, nova_style avatar)
{
    if (avatar != NOVA_STYLE_PABLO && avatar != NOVA_STYLE_GENTLEMAN) {
        return -1;
    }
    writer_t writer;
    if (begin(&writer, out, cap, env, "control.style.set")) {
        return -1;
    }
    raw(&writer, avatar == NOVA_STYLE_GENTLEMAN ? "\"avatar\":\"gentleman\"" :
        "\"avatar\":\"pablo\"");
    return end(&writer);
}

int nova_build_voice_set(char *out, size_t cap, const nova_env_t *e, bool speak) {
    writer_t w; if (begin(&w, out, cap, e, "control.voice.set")) return -1;
    raw(&w, speak ? "\"speak\":true" : "\"speak\":false"); return end(&w);
}
static int listen_start(char *out, size_t cap, const nova_env_t *env, uint32_t max_ms,
                        bool wake)
{
    writer_t writer;
    if (begin(&writer, out, cap, env, "control.listen.start")) {
        return -1;
    }
    raw(&writer, "\"format\":\"pcm16\",\"rate\":16000,\"channels\":1,\"max_ms\":");
    number(&writer, max_ms);
    if (wake) {
        raw(&writer, ",\"wake\":true");
    }
    return end(&writer);
}

int nova_build_listen_start(char *out, size_t cap, const nova_env_t *env, uint32_t max_ms)
{
    return listen_start(out, cap, env, max_ms, false);
}

int nova_build_listen_start_wake(char *out, size_t cap, const nova_env_t *env, uint32_t max_ms)
{
    return listen_start(out, cap, env, max_ms, true);
}
static int stream_message(char *out, size_t cap, const nova_env_t *e, uint32_t id, const char *type) {
    writer_t w; if (begin(&w, out, cap, e, type)) return -1;
    raw(&w, "\"stream_id\":"); number(&w, id); return end(&w);
}
int nova_build_listen_cancel(char *o, size_t c, const nova_env_t *e, uint32_t id) { return stream_message(o,c,e,id,"control.listen.cancel"); }
int nova_build_speak_cancel(char *o, size_t c, const nova_env_t *e, uint32_t id) { return stream_message(o,c,e,id,"control.speak.cancel"); }
int nova_build_speak_done(char *o, size_t c, const nova_env_t *e, uint32_t id) { return stream_message(o,c,e,id,"control.speak.done"); }
