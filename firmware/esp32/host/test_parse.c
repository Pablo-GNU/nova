#include "nova/parse.h"
#include "cJSON.h"
#include <assert.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

#define ENV(t,p) "{\"v\":1,\"id\":\"id\",\"node\":\"node\",\"ref\":null,\"type\":\"" t "\",\"payload\":" p "}"
static nova_msg_t msg;
static void valid(const char *s, nova_msg_kind_t kind) { assert(nova_parse(s, strlen(s), &msg) == 0); assert(msg.kind == kind); }
static void invalid(const char *s) { assert(nova_parse(s, strlen(s), &msg) < 0); }
static size_t allocs, fail_at, live;
static void *test_malloc(size_t n) { if (allocs++ == fail_at) return NULL; void *p = malloc(n); if (p) ++live; return p; }
static void test_free(void *p) { if (p) { assert(live); --live; free(p); } }
static void allocations(void) {
    const char *s = ENV("hello_ack", "{\"accepted_version\":1,\"heartbeat_interval_secs\":15,\"server_time_ms\":3,\"features\":[\"a\",\"b\"],\"limits\":{\"max_listen_secs\":30}}");
    cJSON_Hooks hooks = { test_malloc, test_free }; cJSON_InitHooks(&hooks);
    fail_at = (size_t)-1; allocs = live = 0;
    assert(nova_parse(s, strlen(s), &msg) == 0 && live == 0);
    size_t count = allocs;
    for (size_t i = 0; i < count; ++i) { allocs = 0; fail_at = i; assert(nova_parse(s, strlen(s), &msg) < 0); assert(live == 0); }
    cJSON_InitHooks(NULL);
}
static void depth(void) {
    char s[256]; size_t n = 0;
    const char *a = "{\"v\":1,\"id\":\"i\",\"node\":\"n\",\"type\":\"other\",\"payload\":";
    n = strlen(a); memcpy(s, a, n);
    for (int i=0;i<31;++i) s[n++]='[';
    memcpy(s+n,"\"[{]\"",5); n+=5;
    for (int i=0;i<31;++i) s[n++]=']';
    s[n++]='}'; s[n]=0;
    valid(s, NOVA_MSG_OTHER);
    memmove(s+strlen(a)+1,s+strlen(a),n-strlen(a)+1); s[strlen(a)]='[';
    s[n]=']'; s[n+1]='}'; s[n+2]=0;
    invalid(s);
}
static void fuzz(void) {
    const char *base = ENV("control.transcript", "{\"stream_id\":42,\"text\":\"hola\",\"final\":true}");
    size_t n = strlen(base); unsigned state = 0x12345678u;
    for (int i=0;i<100000;++i) {
        char *p = malloc(n); assert(p); memcpy(p, base, n);
        state = state * 1664525u + 1013904223u; size_t pos = state % n;
        state = state * 1664525u + 1013904223u; p[pos] = (char)(state >> 24);
        (void)nova_parse(p, n, &msg); free(p);
    }
}
int main(void) {
    valid(ENV("trust.update", "{\"next_ca\":\"Aa00\",\"signature\":\"ff\"}"),
        NOVA_MSG_TRUST_UPDATE);
    assert(msg.data.trust_update.next_ca_len == 2 && msg.data.trust_update.signature_len == 1);
    invalid(ENV("trust.update", "{\"next_ca\":\"\",\"signature\":\"aa\"}"));
    invalid(ENV("trust.update", "{\"next_ca\":\"a\",\"signature\":\"aa\"}"));
    invalid(ENV("trust.update", "{\"next_ca\":\"gg\",\"signature\":\"aa\"}"));
    invalid(ENV("trust.update", "{\"next_ca\":\"aa\"}"));
    {
        const char *input = ENV("trust.update", "{\"next_ca\":\"Aa00\",\"signature\":\"ff\"}");
        uint8_t ca[2], sig[1];
        size_t ca_len = 0, sig_len = 0;
        assert(nova_parse_trust_update(input, strlen(input), ca, sizeof(ca), &ca_len,
            sig, sizeof(sig), &sig_len) == 0);
        assert(ca_len == 2 && ca[0] == 0xaa && ca[1] == 0 && sig_len == 1 && sig[0] == 0xff);
        memset(&msg, 0, sizeof(msg));
        assert(nova_parse_trust_update_scratch(input, strlen(input), &msg, ca, sizeof(ca),
            &ca_len, sig, sizeof(sig), &sig_len) == 0);
        assert(msg.kind == NOVA_MSG_TRUST_UPDATE && !strcmp(msg.id, "id") && ca_len == 2 &&
            ca[0] == 0xaa && ca[1] == 0 && sig_len == 1 && sig[0] == 0xff);
        assert(nova_parse_trust_update(input, strlen(input), ca, 1, &ca_len,
            sig, sizeof(sig), &sig_len) < 0);
    }
    {
        size_t ca_chars = NOVA_TRUST_CA_MAX * 2;
        size_t sig_chars = NOVA_TRUST_SIGNATURE_MAX * 2;
        size_t cap = ca_chars + sig_chars + 256;
        char *input = malloc(cap);
        char *ca = malloc(ca_chars + 3);
        char *sig = malloc(sig_chars + 3);
        assert(input && ca && sig);
        memset(ca, 'a', ca_chars + 2);
        memset(sig, 'b', sig_chars + 2);
        ca[ca_chars] = 0;
        sig[sig_chars] = 0;
        const char *format = ENV("trust.update", "{\"next_ca\":\"%s\",\"signature\":\"%s\"}");
        snprintf(input, cap, format, ca, sig);
        valid(input, NOVA_MSG_TRUST_UPDATE);
        ca[ca_chars] = 'a';
        ca[ca_chars + 1] = 'a';
        ca[ca_chars + 2] = 0;
        snprintf(input, cap, format, ca, sig);
        invalid(input);
        ca[ca_chars] = 0;
        sig[sig_chars] = 'b';
        sig[sig_chars + 1] = 'b';
        sig[sig_chars + 2] = 0;
        snprintf(input, cap, format, ca, sig);
        invalid(input);
        free(input);
        free(ca);
        free(sig);
    }
    valid(ENV("control.style.result", "{\"avatar\":\"pablo\"}"), NOVA_MSG_STYLE_RESULT);
    assert(msg.data.style.avatar == NOVA_STYLE_PABLO);
    valid(ENV("control.style.changed", "{\"avatar\":\"gentleman\"}"), NOVA_MSG_STYLE_CHANGED);
    assert(msg.data.style.avatar == NOVA_STYLE_GENTLEMAN);
    valid(ENV("control.style.changed", "{\"avatar\":\"future\"}"), NOVA_MSG_STYLE_CHANGED);
    assert(msg.data.style.avatar == NOVA_STYLE_UNKNOWN);
    invalid(ENV("control.style.result", "{}"));
    invalid(ENV("control.style.changed", "{\"avatar\":1}"));
    valid(ENV("control.quiet.changed", "{\"snapshot\":{}}"), NOVA_MSG_QUIET_CHANGED);
    assert(msg.data.quiet.ok && msg.data.quiet.has_snapshot);
    valid(ENV("control.quiet.result", "{\"ok\":true,\"snapshot\":{}}"),
        NOVA_MSG_QUIET_RESULT);
    assert(msg.data.quiet.ok && msg.data.quiet.has_snapshot);
    valid(ENV("control.quiet.result", "{\"ok\":false,\"code\":\"busy\"}"),
        NOVA_MSG_QUIET_RESULT);
    assert(!msg.data.quiet.ok && !msg.data.quiet.has_snapshot);
    assert(!strcmp(msg.data.quiet.code, "busy"));
    invalid(ENV("control.quiet.changed", "{}"));
    invalid(ENV("control.quiet.result", "{\"ok\":1}"));
    valid(ENV("heartbeat", "{\"timestamp_ms\":7}") " \t\r\n", NOVA_MSG_HEARTBEAT);
    assert(msg.data.heartbeat.timestamp_ms == 7);
    valid(ENV("hello_ack", "{\"accepted_version\":1,\"heartbeat_interval_secs\":15,\"server_time_ms\":3}"), NOVA_MSG_HELLO_ACK);
    assert(msg.data.hello_ack.heartbeat_interval_secs == 15 && !msg.has_ref && !msg.data.hello_ack.has_limits);
    valid(ENV("hello_ack", "{\"accepted_version\":1,\"heartbeat_interval_secs\":15,\"server_time_ms\":3,\"limits\":null}"), NOVA_MSG_HELLO_ACK); assert(!msg.data.hello_ack.has_limits);
    valid(ENV("hello_ack", "{\"accepted_version\":1,\"heartbeat_interval_secs\":15,\"server_time_ms\":3,\"limits\":{\"max_listen_secs\":null,\"follow_up_secs\":1,\"confirm_timeout_secs\":2,\"rate_limit_per_min\":3}}"), NOVA_MSG_HELLO_ACK);
    assert(msg.data.hello_ack.has_limits && !msg.data.hello_ack.max_listen_secs.present && msg.data.hello_ack.follow_up_secs.value == 1 && msg.data.hello_ack.confirm_timeout_secs.value == 2 && msg.data.hello_ack.rate_limit_per_min.value == 3);
    valid(ENV("heartbeat", "{\"timestamp_ms\":123}"), NOVA_MSG_HEARTBEAT); assert(msg.data.heartbeat.timestamp_ms == 123);
    valid(ENV("control.listen.accept", "{\"stream_id\":1,\"codec\":\"pcm16\",\"sample_rate\":16000,\"frame_ms\":20,\"max_secs\":30}"), NOVA_MSG_LISTEN_ACCEPT);
    valid(ENV("control.listen.reject", "{\"reason\":\"busy\"}"), NOVA_MSG_LISTEN_REJECT);
    valid(ENV("control.listen.end", "{\"stream_id\":1,\"reason\":\"limit\"}"), NOVA_MSG_LISTEN_END);
    valid(ENV("control.transcript", "{\"stream_id\":1,\"text\":\"hi\",\"final\":true,\"provider\":null}"), NOVA_MSG_TRANSCRIPT);
    assert(msg.data.transcript.final_ && !msg.data.transcript.provider.present);
    valid(ENV("control.transcript", "{\"stream_id\":1,\"text\":\"hi\",\"final\":false,\"provider\":\"stt\"}"), NOVA_MSG_TRANSCRIPT); assert(msg.data.transcript.provider.present && !msg.data.transcript.final_);
    valid(ENV("control.transcript", "{\"stream_id\":1,\"text\":\"hi\",\"final\":false}"), NOVA_MSG_TRANSCRIPT); assert(!msg.data.transcript.provider.present);
    valid(ENV("control.speak.start", "{\"turn_id\":2,\"stream_id\":1,\"codec\":\"pcm16\",\"sample_rate\":16000,\"text\":\"hi\"}"), NOVA_MSG_SPEAK_START);
    valid(ENV("control.speak.end", "{\"stream_id\":1,\"reason\":\"end\"}"), NOVA_MSG_SPEAK_END); assert(msg.data.speak_end.reason.present);
    valid(ENV("control.speak.end", "{\"stream_id\":1,\"reason\":null}"), NOVA_MSG_SPEAK_END); assert(!msg.data.speak_end.reason.present);
    valid(ENV("control.speak.end", "{\"stream_id\":1}"), NOVA_MSG_SPEAK_END); assert(!msg.data.speak_end.reason.present);
    valid(ENV("control.text.reply", "{\"ref\":\"r\",\"kind\":\"final\",\"text\":\"hello\"}"), NOVA_MSG_TEXT_REPLY); assert(msg.data.text_reply.text.present && !msg.data.text_reply.aborted.present);
    valid(ENV("control.text.reply", "{\"ref\":\"r\",\"kind\":\"final\",\"text\":null,\"turn_id\":null,\"tool\":null,\"aborted\":null,\"code\":null,\"message\":null}"), NOVA_MSG_TEXT_REPLY);
    assert(!msg.data.text_reply.text.present && !msg.data.text_reply.turn_id.present && !msg.data.text_reply.tool.present && !msg.data.text_reply.aborted.present && !msg.data.text_reply.code.present && !msg.data.text_reply.message.present);
    valid(ENV("control.text.reply", "{\"ref\":\"r\",\"kind\":\"final\",\"text\":\"x\",\"turn_id\":1,\"tool\":\"t\",\"aborted\":false,\"code\":\"c\",\"message\":\"m\"}"), NOVA_MSG_TEXT_REPLY);
    assert(msg.data.text_reply.text.present && msg.data.text_reply.turn_id.present && msg.data.text_reply.tool.present && msg.data.text_reply.aborted.present && !msg.data.text_reply.aborted.value && msg.data.text_reply.code.present && msg.data.text_reply.message.present);
    valid(ENV("control.turn.event", "{\"turn_id\":2,\"origin\":\"node\",\"kind\":\"delta\"}"), NOVA_MSG_TURN_EVENT); assert(!msg.data.turn_event.position.present && !msg.data.turn_event.conversation_id.present);
    valid(ENV("control.turn.event", "{\"turn_id\":2,\"origin\":\"node\",\"kind\":\"delta\",\"conversation_id\":null,\"position\":null,\"text\":null,\"message\":null,\"tool\":null,\"code\":null,\"aborted\":null}"), NOVA_MSG_TURN_EVENT); assert(!msg.data.turn_event.position.present && !msg.data.turn_event.conversation_id.present);
    valid(ENV("control.turn.event", "{\"turn_id\":2,\"origin\":\"node\",\"kind\":\"delta\",\"conversation_id\":\"c\",\"position\":2,\"text\":\"t\",\"message\":\"m\",\"tool\":\"tool\",\"code\":\"c\",\"aborted\":true}"), NOVA_MSG_TURN_EVENT);
    assert(msg.data.turn_event.position.present && msg.data.turn_event.position.value==2 && msg.data.turn_event.conversation_id.present && msg.data.turn_event.text.present && msg.data.turn_event.message.present && msg.data.turn_event.tool.present && msg.data.turn_event.code.present && msg.data.turn_event.aborted.present && msg.data.turn_event.aborted.value);
    valid(ENV("error", "{\"code\":\"busy\",\"message\":\"error\",\"ref\":\"r\"}"), NOVA_MSG_ERROR); assert(msg.data.error.ref.present);
    valid(ENV("error", "{\"code\":\"busy\",\"message\":\"error\",\"ref\":null}"), NOVA_MSG_ERROR); assert(!msg.data.error.ref.present);
    valid(ENV("error", "{\"code\":\"busy\",\"message\":\"error\"}"), NOVA_MSG_ERROR); assert(!msg.data.error.ref.present);
    valid(ENV("future.type", "42"), NOVA_MSG_OTHER);
    valid(ENV("future.type", "{\"x\\u0000y\":\"a\\u0000b\"}"), NOVA_MSG_OTHER);
    invalid("{\"v\":1,\"id\":\"a\\u0000b\",\"node\":\"n\",\"type\":\"future\"}");
    invalid(ENV("heartbeat", "{\"timestamp_ms\\u0000x\":1}"));
    invalid("{"); invalid(ENV("heartbeat", "{\"timestamp_ms\":1}") "x");
    invalid("{\"v\":2,\"id\":\"i\",\"node\":\"n\",\"type\":\"x\"}");
    invalid("{\"v\":1,\"v\":1,\"id\":\"i\",\"node\":\"n\",\"type\":\"x\"}");
    invalid(ENV("heartbeat", "{\"timestamp_ms\":1,\"timestamp_ms\":2}"));
    invalid(ENV("heartbeat", "{}")); invalid(ENV("heartbeat", "{\"timestamp_ms\":\"1\"}"));
    invalid(ENV("heartbeat", "{\"timestamp_ms\":-1}")); invalid(ENV("heartbeat", "{\"timestamp_ms\":1.5}"));
    invalid(ENV("heartbeat", "{\"timestamp_ms\":9007199254740994}"));
    invalid(ENV("heartbeat", "{\"timestamp_ms\":9007199254740993}"));
    valid(ENV("heartbeat", "{\"timestamp_ms\":9007199254740992}"), NOVA_MSG_HEARTBEAT); assert(msg.data.heartbeat.timestamp_ms == UINT64_C(9007199254740992));
    valid(ENV("heartbeat", "{\"timestamp_ms\":1.0e2,\"ignored\":0.125}"), NOVA_MSG_HEARTBEAT); assert(msg.data.heartbeat.timestamp_ms == 100);
    invalid(ENV("heartbeat", "{\"timestamp_ms\":01}"));
    invalid(ENV("heartbeat", "{\"timestamp_ms\":1.00000000000000001}"));
    invalid("{\"v\":1,\"id\":\"x\ny\",\"node\":\"n\",\"type\":\"x\"}");
    invalid(ENV("control.listen.end", "{\"stream_id\":4294967296,\"reason\":\"limit\"}"));
    char s[2048]; memset(s, 'a', 130); s[130]=0;
    char buf[4096]; snprintf(buf,sizeof buf,"{\"v\":1,\"id\":\"%s\",\"node\":\"n\",\"type\":\"x\"}",s); invalid(buf);
    memset(s,'x',1023); memcpy(s+1023,"\xC3\xB1Z",4);
    snprintf(buf,sizeof buf,ENV("control.transcript", "{\"stream_id\":1,\"text\":\"%s\",\"final\":true}"),s);
    valid(buf,NOVA_MSG_TRANSCRIPT); assert(msg.data.transcript.truncated && strlen(msg.data.transcript.text)==1023);
    allocations(); depth(); fuzz(); puts("parser tests passed"); return 0;
}
