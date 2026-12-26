#ifndef NOVA_PROTO_H
#define NOVA_PROTO_H
#include <stdbool.h>
#include <stddef.h>
#include <stdint.h>

typedef enum { NOVA_STYLE_UNKNOWN, NOVA_STYLE_PABLO, NOVA_STYLE_GENTLEMAN } nova_style;

typedef struct { uint64_t now_ms; uint8_t random[10]; const char *node; const char *ref; } nova_env_t;
/* Builders return the byte length excluding the terminating NUL. The capacity
 * must include that NUL. On failure the output contents are unspecified. */
int nova_ulid(char out[27], uint64_t now_ms, const uint8_t random[10]);
int nova_build_cert_renew(char *, size_t, const nova_env_t *, const uint8_t *, size_t,
    const char *);
/* reason is NULL, "invalid", or "storage"; fingerprint is 96 lowercase hex digits. */
int nova_build_trust_update_result(char *, size_t, const nova_env_t *, const char *, bool,
    const char *);
int nova_build_hello(char *, size_t, const nova_env_t *, const char *, int);
int nova_build_heartbeat(char *, size_t, const nova_env_t *, uint64_t);
int nova_build_quiet_get(char *, size_t, const nova_env_t *);
int nova_build_quiet_set(char *, size_t, const nova_env_t *, bool);
int nova_build_style_get(char *, size_t, const nova_env_t *);
int nova_build_style_set(char *, size_t, const nova_env_t *, nova_style);
int nova_build_voice_set(char *, size_t, const nova_env_t *, bool);
int nova_build_listen_start(char *, size_t, const nova_env_t *, uint32_t);
int nova_build_listen_start_wake(char *, size_t, const nova_env_t *, uint32_t);
int nova_build_listen_cancel(char *, size_t, const nova_env_t *, uint32_t);
int nova_build_speak_cancel(char *, size_t, const nova_env_t *, uint32_t);
int nova_build_speak_done(char *, size_t, const nova_env_t *, uint32_t);
#endif
