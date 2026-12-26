#ifndef NOVA_PARSE_H
#define NOVA_PARSE_H
#include <stdbool.h>
#include <stddef.h>
#include <stdint.h>
#include "nova/proto.h"
#define NOVA_ID_SIZE 129
#define NOVA_TEXT_SIZE 1025
#define NOVA_FEATURES_MAX 16
#define NOVA_TRUST_CA_MAX 16384u
#define NOVA_TRUST_SIGNATURE_MAX 8192u

typedef enum { NOVA_MSG_OTHER, NOVA_MSG_HELLO_ACK, NOVA_MSG_HEARTBEAT, NOVA_MSG_LISTEN_ACCEPT, NOVA_MSG_LISTEN_REJECT, NOVA_MSG_LISTEN_END, NOVA_MSG_TRANSCRIPT, NOVA_MSG_SPEAK_START, NOVA_MSG_SPEAK_END, NOVA_MSG_TEXT_REPLY, NOVA_MSG_TURN_EVENT, NOVA_MSG_ERROR, NOVA_MSG_STYLE_RESULT, NOVA_MSG_STYLE_CHANGED, NOVA_MSG_QUIET_RESULT, NOVA_MSG_QUIET_CHANGED, NOVA_MSG_TRUST_UPDATE } nova_msg_kind_t;
typedef struct { bool present; uint64_t value; } nova_optional_u64_t;
typedef struct { bool present, value; } nova_optional_bool_t;
typedef struct { bool present; char value[NOVA_ID_SIZE]; } nova_optional_id_t;
typedef struct { bool present, truncated; char value[NOVA_TEXT_SIZE]; } nova_optional_text_t;
typedef struct {
    nova_msg_kind_t kind;
    char id[NOVA_ID_SIZE], node[NOVA_ID_SIZE], ref[NOVA_ID_SIZE]; bool has_ref;
    union {
        struct { uint64_t accepted_version, heartbeat_interval_secs, server_time_ms, accepted_minor; size_t features_count; char features[NOVA_FEATURES_MAX][NOVA_ID_SIZE]; bool has_limits; nova_optional_u64_t max_listen_secs, follow_up_secs, confirm_timeout_secs, rate_limit_per_min; } hello_ack;
        struct { uint64_t timestamp_ms; } heartbeat;
        struct { nova_style avatar; } style;
        struct { bool ok; bool has_snapshot; char code[NOVA_ID_SIZE]; } quiet;
        struct { size_t next_ca_len, signature_len; } trust_update;
        struct { uint32_t stream_id, sample_rate, frame_ms, max_secs; char codec[NOVA_ID_SIZE]; } listen_accept;
        struct { char reason[NOVA_ID_SIZE]; } listen_reject;
        struct { uint32_t stream_id; char reason[NOVA_ID_SIZE]; } listen_end;
        struct { uint32_t stream_id; char text[NOVA_TEXT_SIZE]; bool truncated, final_; nova_optional_id_t provider; } transcript;
        struct { uint64_t turn_id; uint32_t stream_id, sample_rate; char codec[NOVA_ID_SIZE], text[NOVA_TEXT_SIZE]; bool truncated; } speak_start;
        struct { uint32_t stream_id; nova_optional_id_t reason; } speak_end;
        struct { char ref[NOVA_ID_SIZE], kind[NOVA_ID_SIZE]; nova_optional_u64_t turn_id; nova_optional_text_t text, message; nova_optional_id_t tool, code; nova_optional_bool_t aborted; } text_reply;
        struct { nova_optional_id_t conversation_id; uint64_t turn_id; char origin[NOVA_ID_SIZE], kind[NOVA_ID_SIZE]; nova_optional_text_t text, message; nova_optional_id_t tool, code; nova_optional_bool_t aborted; nova_optional_u64_t position; } turn_event;
        struct { char code[NOVA_ID_SIZE], message[NOVA_TEXT_SIZE]; bool truncated; nova_optional_id_t ref; } error;
    } data;
} nova_msg_t;
/* Input need not be NUL-terminated. Outputs are defined only on success. */
int nova_parse(const char *json, size_t len, nova_msg_t *out);
/* Decode a validated trust.update into caller-owned buffers. */
int nova_parse_trust_update(const char *json, size_t len, uint8_t *ca, size_t ca_cap,
    size_t *ca_len, uint8_t *signature, size_t signature_cap, size_t *signature_len);
int nova_parse_trust_update_scratch(const char *json, size_t len, nova_msg_t *scratch,
    uint8_t *ca, size_t ca_cap, size_t *ca_len, uint8_t *signature, size_t signature_cap,
    size_t *signature_len);
#endif
