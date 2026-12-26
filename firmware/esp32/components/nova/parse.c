#include "nova/parse.h"
#include "json_internal.h"
#include <math.h>
#include <string.h>

/* A preflight depth bound prevents cJSON recursing on untrusted deep input. */
static int preflight(const char *s, size_t n, unsigned max_depth) {
    unsigned depth = 0; int string = 0, escape = 0;
    for (size_t i = 0; i < n; ++i) {
        unsigned char c = (unsigned char)s[i];
        if (!c) return -1;
        if (string) {
            if (escape) escape = 0;
            else if (c == '\\') escape = 1;
            else if (c == '"') string = 0;
        } else if (c == '"') string = 1;
        else if (c == '[' || c == '{') { if (++depth > max_depth) return -1; }
        else if (c == ']' || c == '}') { if (!depth) return -1; --depth; }
    }
    return string || depth ? -1 : 0;
}
/* cJSON stores numbers as doubles. Mark non-integral and unsafe numeric
 * tokens before conversion, including values rounded by strtod. Unknown
 * fields remain ignored because only requested numeric fields are read. */
static int unsafe_number(const char *s, size_t n) {
    size_t i=0, frac=0, digits=0, trailing=0; int after=0, expneg=0; long exp=0;
    if (s[i]=='-') return 1;
    while (i<n && s[i]!='e' && s[i]!='E') {
        char c=s[i++]; if (c=='.') { after=1; continue; }
        ++digits; if (after) ++frac; trailing = c=='0' ? trailing+1 : 0;
    }
    if (i<n) {
        ++i; if (i<n && (s[i]=='+' || s[i]=='-')) { expneg=s[i]=='-'; ++i; }
        while (i<n) { if (exp<1000000) exp=exp*10+(s[i]-'0'); ++i; }
    }
    if (trailing==digits) return 0;
    if (expneg) exp=-exp;
    long shift = exp - (long)frac;
    if (shift<0 && (unsigned long)(-shift)>trailing) return 1;
    size_t keep=digits; if (shift<0) keep -= (size_t)-shift;
    if (shift>16) return 1;
    uint64_t value=0; size_t seen=0;
    for (i=0;i<n && s[i]!='e' && s[i]!='E';++i) if (s[i]!='.') {
        if (seen++ >= keep) break;
        unsigned d=(unsigned)(s[i]-'0');
        if (value > (UINT64_C(9007199254740992)-d)/10) return 1;
        value=value*10+d;
    }
    while (shift-- > 0) { if (value>UINT64_C(9007199254740992)/10) return 1; value*=10; }
    return value>UINT64_C(9007199254740992);
}
typedef struct { cJSON *node, *next; int state; } scan_frame;
static void ws(const char *s, size_t n, size_t *i) { while (*i<n && (s[*i]==' ' || s[*i]=='\t' || s[*i]=='\r' || s[*i]=='\n')) ++*i; }
static int scan_string(const char *s, size_t n, size_t *i) {
    int embedded_nul=0;
    if (*i>=n || s[(*i)++]!='"') return -1;
    while (*i<n) {
        unsigned char c=(unsigned char)s[(*i)++];
        if (c=='"') return embedded_nul;
        if (c<0x20) return -1;
        if (c=='\\') {
            if (*i>=n) return -1;
            c=(unsigned char)s[(*i)++];
            if (c=='u') {
                unsigned value=0;
                for (int k=0;k<4;++k) {
                    if (*i>=n) return -1;
                    unsigned char h=(unsigned char)s[(*i)++];
                    if (h>='0' && h<='9') value=value*16+h-'0';
                    else if (h>='a' && h<='f') value=value*16+h-'a'+10;
                    else if (h>='A' && h<='F') value=value*16+h-'A'+10;
                    else return -1;
                }
                if (!value) embedded_nul=1; /* cJSON cannot represent embedded NUL */
            } else if (!strchr("\"\\/bfnrt",c)) return -1;
        } else if (c>=0x80) {
            unsigned need; unsigned char lo=0x80, hi=0xbf;
            if (c>=0xc2 && c<=0xdf) need=1;
            else if (c>=0xe0 && c<=0xef) { need=2; if(c==0xe0) lo=0xa0; if(c==0xed) hi=0x9f; }
            else if (c>=0xf0 && c<=0xf4) { need=3; if(c==0xf0) lo=0x90; if(c==0xf4) hi=0x8f; }
            else return -1;
            for (unsigned k=0;k<need;++k) {
                if (*i>=n) return -1;
                unsigned char b=(unsigned char)s[(*i)++];
                if (b<(k?0x80:lo) || b>(k?0xbf:hi)) return -1;
            }
        }
    }
    return -1;
}
static int strict_json(const char *s, size_t n, cJSON *root, unsigned max_depth,
    scan_frame *stack) {
    size_t depth=0, i=0; cJSON *value=root; int expect=1;
    for (;;) {
        ws(s,n,&i);
        if (expect) {
            if (i>=n || !value) return -1;
            char c=s[i];
            if (c=='{' || c=='[') {
                if (depth>=max_depth || (c=='{' ? !cJSON_IsObject(value) : !cJSON_IsArray(value))) return -1;
                ++i; stack[depth++]=(scan_frame){value,value->child,0}; expect=0; continue;
            }
            if (c=='"') { int r=scan_string(s,n,&i); if (!cJSON_IsString(value) || r<0) return -1; if (r) value->type |= NOVA_EMBEDDED_NUL; }
            else if (c=='-' || (c>='0' && c<='9')) {
                size_t start=i; if (s[i]=='-') ++i;
                if (i>=n) return -1;
                if (s[i]=='0') ++i;
                else if (s[i]>='1' && s[i]<='9') { do { ++i; } while (i<n && s[i]>='0' && s[i]<='9'); }
                else return -1;
                if (i<n && s[i]=='.') { ++i; size_t b=i; while (i<n && s[i]>='0' && s[i]<='9') ++i; if(i==b) return -1; }
                if (i<n && (s[i]=='e' || s[i]=='E')) { ++i; if (i<n && (s[i]=='+' || s[i]=='-')) ++i; size_t b=i; while (i<n && s[i]>='0' && s[i]<='9') ++i; if(i==b) return -1; }
                if (!cJSON_IsNumber(value)) return -1;
                if (unsafe_number(s+start,i-start)) value->valuedouble=NAN;
            } else {
                const char *literal = c=='t' ? "true" : c=='f' ? "false" : c=='n' ? "null" : "";
                size_t k=strlen(literal); if (!k || k>n-i || memcmp(s+i,literal,k)) return -1; i+=k;
                if ((c=='t' && !cJSON_IsTrue(value)) || (c=='f' && !cJSON_IsFalse(value)) || (c=='n' && !cJSON_IsNull(value))) return -1;
            }
            expect=0;
        }
        if (!depth) { ws(s,n,&i); return i==n ? 0 : -1; }
        scan_frame *f=&stack[depth-1]; int object=cJSON_IsObject(f->node); ws(s,n,&i);
        if (f->state==0 || f->state==2) {
            if (i<n && s[i]==(object ? '}' : ']') && f->state==0) { ++i; --depth; continue; }
            if (!f->next) return -1;
            if (object) { int r=scan_string(s,n,&i); if (r<0) return -1; if (r) f->node->type |= NOVA_EMBEDDED_NUL; ws(s,n,&i); if (i>=n || s[i++]!=':') return -1; ws(s,n,&i); }
            value=f->next; f->next=f->next->next; f->state=1; expect=1; continue;
        }
        if (i<n && s[i]==',') { ++i; f->state=2; continue; }
        if (i<n && s[i]==(object ? '}' : ']') && !f->next) { ++i; --depth; continue; }
        return -1;
    }
}
static int duplicates(const cJSON *o) {
    const cJSON *a, *b;
    if (!cJSON_IsObject(o) || (o->type & NOVA_EMBEDDED_NUL)) return -1;
    cJSON_ArrayForEach(a, o) {
        for (b = a->next; b; b = b->next)
            if (!strcmp(a->string, b->string)) return -1;
    }
    return 0;
}
cJSON *nova_json_parse_object_depth(const char *json, size_t len, unsigned max_depth)
{
    const char *end;
    cJSON *root;
    scan_frame local_stack[33];
    scan_frame *stack = local_stack;
    int bad;
    if (!json || !len || max_depth == 0 || max_depth > 128 ||
        preflight(json, len, max_depth)) return NULL;
    root = cJSON_ParseWithLengthOpts(json, len, &end, 0);
    if (!root) return NULL;
    if (max_depth > 32) {
        stack = cJSON_malloc((max_depth + 1) * sizeof(*stack));
        if (!stack) {
            cJSON_Delete(root);
            return NULL;
        }
    }
    while ((size_t)(end - json) < len &&
        (*end == ' ' || *end == '\t' || *end == '\r' || *end == '\n')) ++end;
    bad = (size_t)(end - json) != len ||
        strict_json(json, len, root, max_depth, stack) || duplicates(root);
    if (stack != local_stack) cJSON_free(stack);
    if (bad) {
        cJSON_Delete(root);
        return NULL;
    }
    return root;
}
cJSON *nova_json_parse_object(const char *json, size_t len)
{
    return nova_json_parse_object_depth(json, len, 32);
}
static const cJSON *field(const cJSON *o, const char *key) { return cJSON_GetObjectItemCaseSensitive(o, key); }
static int u64(const cJSON *v, uint64_t max, uint64_t *out) {
    if (!cJSON_IsNumber(v) || !isfinite(v->valuedouble) || v->valuedouble < 0 ||
        v->valuedouble > 9007199254740992.0 || v->valuedouble > (double)max ||
        floor(v->valuedouble) != v->valuedouble) return -1;
    *out = (uint64_t)v->valuedouble; return 0;
}
static int num(const cJSON *o, const char *name, uint64_t max, uint64_t *v) { return u64(field(o, name), max, v); }
static int num32(const cJSON *o, const char *name, uint32_t *v) { uint64_t n; if (num(o,name,UINT32_MAX,&n)) return -1; *v = (uint32_t)n; return 0; }
static int optnum(const cJSON *o, const char *name, uint64_t max, nova_optional_u64_t *v) {
    const cJSON *p = field(o,name); if (!p || cJSON_IsNull(p)) return 0;
    if (u64(p,max,&v->value)) return -1;
    v->present = true; return 0;
}
static int boolean(const cJSON *o, const char *name, bool *v) {
    const cJSON *p = field(o,name); if (!cJSON_IsBool(p)) return -1; *v = cJSON_IsTrue(p); return 0;
}
static int optbool(const cJSON *o, const char *name, nova_optional_bool_t *v) {
    const cJSON *p = field(o,name); if (!p || cJSON_IsNull(p)) return 0;
    if (boolean(o,name,&v->value)) return -1;
    v->present = true; return 0;
}
static int copy(const cJSON *v, char *out, size_t cap, bool *truncated) {
    if (!cJSON_IsString(v) || !v->valuestring || (v->type & NOVA_EMBEDDED_NUL)) return -1;
    size_t n = strlen(v->valuestring);
    if (n >= cap) {
        if (!truncated) return -1;
        n = cap - 1;
        while (n && (((unsigned char)v->valuestring[n] & 0xC0) == 0x80)) --n;
        *truncated = true;
    }
    memcpy(out, v->valuestring, n); out[n] = 0; return 0;
}
static int id(const cJSON *o, const char *name, char *v) { return copy(field(o,name),v,NOVA_ID_SIZE,NULL); }
static int text(const cJSON *o, const char *name, char *v, bool *truncated) { return copy(field(o,name),v,NOVA_TEXT_SIZE,truncated); }
static int optid(const cJSON *o, const char *name, nova_optional_id_t *v) {
    const cJSON *p = field(o,name); if (!p || cJSON_IsNull(p)) return 0;
    if (copy(p,v->value,sizeof v->value,NULL)) return -1;
    v->present = true; return 0;
}
static int opttext(const cJSON *o, const char *name, nova_optional_text_t *v) {
    const cJSON *p = field(o,name); if (!p || cJSON_IsNull(p)) return 0;
    if (copy(p,v->value,sizeof v->value,&v->truncated)) return -1;
    v->present = true; return 0;
}
static int is_one(const char *s, const char *const *values, size_t n) {
    for (size_t i=0;i<n;++i) if (!strcmp(s,values[i])) return 1;
    return 0;
}
static int trust_hex(const cJSON *item, size_t max, size_t *len, uint8_t *out)
{
    size_t n;
    if (!cJSON_IsString(item) || !item->valuestring || (item->type & NOVA_EMBEDDED_NUL)) {
        return -1;
    }
    n = strlen(item->valuestring);
    if (!n || (n & 1) || n / 2 > max) {
        return -1;
    }
    for (size_t i = 0; i < n; i++) {
        unsigned char c = (unsigned char)item->valuestring[i];
        unsigned value;
        if (c >= '0' && c <= '9') {
            value = c - '0';
        } else if (c >= 'a' && c <= 'f') {
            value = c - 'a' + 10;
        } else if (c >= 'A' && c <= 'F') {
            value = c - 'A' + 10;
        } else {
            return -1;
        }
        if (out) {
            if (!(i & 1)) {
                out[i / 2] = (uint8_t)(value << 4);
            } else {
                out[i / 2] |= (uint8_t)value;
            }
        }
    }
    *len = n / 2;
    return 0;
}

#define TRY(x) do { if ((x) < 0) goto fail; } while (0)
#define IS(x) (!strcmp(type, x))
static int parse_impl(const char *json, size_t len, nova_msg_t *out, uint8_t *ca,
    size_t ca_cap, uint8_t *signature, size_t signature_cap)
{
    const cJSON *p, *v; uint64_t n; nova_msg_t *m = out;
    if (!json || !out) return -1;
    memset(m, 0, sizeof(*m));
    cJSON *root = nova_json_parse_object(json, len);
    if (!root) return -1;
    TRY(num(root,"v",UINT64_MAX,&n)); if (n != 1) goto fail;
    TRY(id(root,"id",m->id)); TRY(id(root,"node",m->node));
    v = field(root,"ref"); if (v && !cJSON_IsNull(v)) { TRY(copy(v,m->ref,sizeof m->ref,NULL)); m->has_ref=true; }
    v = field(root,"type"); if (!cJSON_IsString(v) || (v->type & NOVA_EMBEDDED_NUL)) goto fail;
    const char *type = v->valuestring;
    if (!IS("trust.update") && !IS("hello_ack") && !IS("heartbeat") && !IS("control.listen.accept") && !IS("control.listen.reject") && !IS("control.listen.end") && !IS("control.transcript") && !IS("control.speak.start") && !IS("control.speak.end") && !IS("control.text.reply") && !IS("control.turn.event") && !IS("error") && !IS("control.style.result") && !IS("control.style.changed") && !IS("control.quiet.result") && !IS("control.quiet.changed")) { m->kind=NOVA_MSG_OTHER; goto success; }
    p = field(root,"payload"); if (duplicates(p)) goto fail;
    if (IS("trust.update")) {
        m->kind = NOVA_MSG_TRUST_UPDATE;
        TRY(trust_hex(field(p, "next_ca"), NOVA_TRUST_CA_MAX,
            &m->data.trust_update.next_ca_len, NULL));
        TRY(trust_hex(field(p, "signature"), NOVA_TRUST_SIGNATURE_MAX,
            &m->data.trust_update.signature_len, NULL));
        if (ca || signature) {
            size_t ignored;
            if (!ca || !signature || m->data.trust_update.next_ca_len > ca_cap ||
                m->data.trust_update.signature_len > signature_cap) {
                goto fail;
            }
            TRY(trust_hex(field(p, "next_ca"), ca_cap, &ignored, ca));
            TRY(trust_hex(field(p, "signature"), signature_cap, &ignored, signature));
        }
    } else if (IS("hello_ack")) {
        m->kind=NOVA_MSG_HELLO_ACK;
        TRY(num(p,"accepted_version",UINT64_MAX,&m->data.hello_ack.accepted_version));
        TRY(num(p,"heartbeat_interval_secs",UINT64_MAX,&m->data.hello_ack.heartbeat_interval_secs));
        TRY(num(p,"server_time_ms",UINT64_MAX,&m->data.hello_ack.server_time_ms));
        v=field(p,"accepted_minor"); if (v) TRY(u64(v,UINT64_MAX,&m->data.hello_ack.accepted_minor));
        v=field(p,"features"); if (v) { const cJSON *a; if (!cJSON_IsArray(v)) goto fail; cJSON_ArrayForEach(a,v) { size_t i=m->data.hello_ack.features_count; if (i>=NOVA_FEATURES_MAX) goto fail; TRY(copy(a,m->data.hello_ack.features[i],NOVA_ID_SIZE,NULL)); ++m->data.hello_ack.features_count; } }
        v=field(p,"limits"); if (v && !cJSON_IsNull(v)) { if (!cJSON_IsObject(v) || (v->type & NOVA_EMBEDDED_NUL)) goto fail; m->data.hello_ack.has_limits=true;
            TRY(optnum(v,"max_listen_secs",UINT64_MAX,&m->data.hello_ack.max_listen_secs)); TRY(optnum(v,"follow_up_secs",UINT64_MAX,&m->data.hello_ack.follow_up_secs)); TRY(optnum(v,"confirm_timeout_secs",UINT64_MAX,&m->data.hello_ack.confirm_timeout_secs)); TRY(optnum(v,"rate_limit_per_min",UINT64_MAX,&m->data.hello_ack.rate_limit_per_min)); }
    } else if (IS("control.style.result") || IS("control.style.changed")) {
        char avatar[NOVA_ID_SIZE];
        TRY(id(p, "avatar", avatar));
        m->kind = IS("control.style.result") ? NOVA_MSG_STYLE_RESULT : NOVA_MSG_STYLE_CHANGED;
        m->data.style.avatar = !strcmp(avatar, "pablo") ? NOVA_STYLE_PABLO :
            !strcmp(avatar, "gentleman") ? NOVA_STYLE_GENTLEMAN : NOVA_STYLE_UNKNOWN;
    } else if (IS("control.quiet.result") || IS("control.quiet.changed")) {
        bool changed = IS("control.quiet.changed");
        m->kind = changed ? NOVA_MSG_QUIET_CHANGED : NOVA_MSG_QUIET_RESULT;
        m->data.quiet.has_snapshot = cJSON_IsObject(field(p, "snapshot"));
        if (changed) {
            if (!m->data.quiet.has_snapshot) {
                goto fail;
            }
            m->data.quiet.ok = true;
        } else {
            TRY(boolean(p, "ok", &m->data.quiet.ok));
            v = field(p, "code");
            if (cJSON_IsString(v)) {
                TRY(copy(v, m->data.quiet.code, sizeof m->data.quiet.code, NULL));
            }
        }
    } else if (IS("heartbeat")) { m->kind=NOVA_MSG_HEARTBEAT; TRY(num(p,"timestamp_ms",UINT64_MAX,&m->data.heartbeat.timestamp_ms));
    } else if (IS("control.listen.accept")) { m->kind=NOVA_MSG_LISTEN_ACCEPT; TRY(num32(p,"stream_id",&m->data.listen_accept.stream_id)); TRY(id(p,"codec",m->data.listen_accept.codec)); TRY(num32(p,"sample_rate",&m->data.listen_accept.sample_rate)); TRY(num32(p,"frame_ms",&m->data.listen_accept.frame_ms)); TRY(num32(p,"max_secs",&m->data.listen_accept.max_secs));
    } else if (IS("control.listen.reject")) { m->kind=NOVA_MSG_LISTEN_REJECT; TRY(id(p,"reason",m->data.listen_reject.reason));
    } else if (IS("control.listen.end")) { m->kind=NOVA_MSG_LISTEN_END; TRY(num32(p,"stream_id",&m->data.listen_end.stream_id)); TRY(id(p,"reason",m->data.listen_end.reason));
    } else if (IS("control.transcript")) { m->kind=NOVA_MSG_TRANSCRIPT; TRY(num32(p,"stream_id",&m->data.transcript.stream_id)); TRY(text(p,"text",m->data.transcript.text,&m->data.transcript.truncated)); TRY(boolean(p,"final",&m->data.transcript.final_)); TRY(optid(p,"provider",&m->data.transcript.provider));
    } else if (IS("control.speak.start")) { m->kind=NOVA_MSG_SPEAK_START; TRY(num(p,"turn_id",UINT64_MAX,&m->data.speak_start.turn_id)); TRY(num32(p,"stream_id",&m->data.speak_start.stream_id)); TRY(id(p,"codec",m->data.speak_start.codec)); TRY(num32(p,"sample_rate",&m->data.speak_start.sample_rate)); TRY(text(p,"text",m->data.speak_start.text,&m->data.speak_start.truncated));
    } else if (IS("control.speak.end")) { m->kind=NOVA_MSG_SPEAK_END; TRY(num32(p,"stream_id",&m->data.speak_end.stream_id)); TRY(optid(p,"reason",&m->data.speak_end.reason));
    } else if (IS("control.text.reply")) { static const char *const kinds[]={"delta","tool","final","error"}; m->kind=NOVA_MSG_TEXT_REPLY;
        TRY(id(p,"ref",m->data.text_reply.ref)); TRY(id(p,"kind",m->data.text_reply.kind)); if (!is_one(m->data.text_reply.kind,kinds,4)) goto fail;
        TRY(optnum(p,"turn_id",UINT64_MAX,&m->data.text_reply.turn_id)); TRY(opttext(p,"text",&m->data.text_reply.text)); TRY(optid(p,"tool",&m->data.text_reply.tool)); TRY(optbool(p,"aborted",&m->data.text_reply.aborted)); TRY(optid(p,"code",&m->data.text_reply.code)); TRY(opttext(p,"message",&m->data.text_reply.message));
    } else if (IS("control.turn.event")) { static const char *const kinds[]={"queued","user","started","delta","tool","final","error","cancelled"}; m->kind=NOVA_MSG_TURN_EVENT;
        TRY(optid(p,"conversation_id",&m->data.turn_event.conversation_id)); TRY(num(p,"turn_id",UINT64_MAX,&m->data.turn_event.turn_id)); TRY(id(p,"origin",m->data.turn_event.origin)); TRY(id(p,"kind",m->data.turn_event.kind)); if (!is_one(m->data.turn_event.kind,kinds,8)) goto fail;
        TRY(opttext(p,"text",&m->data.turn_event.text)); TRY(optid(p,"tool",&m->data.turn_event.tool)); TRY(optbool(p,"aborted",&m->data.turn_event.aborted)); TRY(optid(p,"code",&m->data.turn_event.code)); TRY(opttext(p,"message",&m->data.turn_event.message)); TRY(optnum(p,"position",UINT32_MAX,&m->data.turn_event.position));
    } else { m->kind=NOVA_MSG_ERROR; TRY(id(p,"code",m->data.error.code)); TRY(text(p,"message",m->data.error.message,&m->data.error.truncated)); TRY(optid(p,"ref",&m->data.error.ref)); }
success:
    cJSON_Delete(root); return 0;
fail:
    cJSON_Delete(root); return -1;
}

int nova_parse(const char *json, size_t len, nova_msg_t *out)
{
    return parse_impl(json, len, out, NULL, 0, NULL, 0);
}

int nova_parse_trust_update_scratch(const char *json, size_t len, nova_msg_t *scratch,
    uint8_t *ca, size_t ca_cap, size_t *ca_len, uint8_t *signature, size_t signature_cap,
    size_t *signature_len)
{
    if (!scratch || !ca || !ca_len || !signature || !signature_len ||
        parse_impl(json, len, scratch, ca, ca_cap, signature, signature_cap) ||
        scratch->kind != NOVA_MSG_TRUST_UPDATE) {
        return -1;
    }
    *ca_len = scratch->data.trust_update.next_ca_len;
    *signature_len = scratch->data.trust_update.signature_len;
    return 0;
}

int nova_parse_trust_update(const char *json, size_t len, uint8_t *ca, size_t ca_cap,
    size_t *ca_len, uint8_t *signature, size_t signature_cap, size_t *signature_len)
{
    nova_msg_t msg;
    return nova_parse_trust_update_scratch(json, len, &msg, ca, ca_cap, ca_len, signature,
        signature_cap, signature_len);
}
