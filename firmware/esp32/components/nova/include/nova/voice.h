#ifndef NOVA_VOICE_H
#define NOVA_VOICE_H

#include <stddef.h>
#include <stdint.h>
#include "nova/parse.h"

typedef enum {
    NOVA_VOICE_OFFLINE,
    NOVA_VOICE_IDLE,
    NOVA_VOICE_LISTENING,
    NOVA_VOICE_THINKING,
    NOVA_VOICE_SPEAKING
} nova_voice_state;

typedef enum {
    NOVA_VOICE_REASON_NONE,
    NOVA_VOICE_REASON_REJECTED,
    NOVA_VOICE_REASON_NOTHING_HEARD,
    NOVA_VOICE_REASON_TIMEOUT,
    NOVA_VOICE_REASON_CORE_ERROR,
    NOVA_VOICE_REASON_CONNECTION_LOST,
    NOVA_VOICE_REASON_PLAYBACK
} nova_voice_reason;

typedef struct {
    int (*send)(void *, int, const uint8_t *, size_t);
    void (*mic)(void *, int);
    /* A start during a drain queues behind it; play_stop discards all queued audio. */
    void (*play_start)(void *, uint32_t);
    void (*play)(void *, const int16_t *, size_t);
    void (*play_end)(void *);
    void (*play_stop)(void *);
    void (*changed)(void *);
    uint64_t (*now)(void *);
    uint64_t (*ticks_ms)(void *);
    int (*random)(void *, uint8_t *, size_t);
    void *ctx;
    const char *node;
} nova_voice_config;

typedef struct nova_voice nova_voice;

typedef struct {
    nova_voice_state state;
    nova_voice_reason reason;
    int muted;
    int follow_up;
    int notice;
    int recording_limit_reached;
    char transcript[NOVA_TEXT_SIZE];
    char reply[NOVA_TEXT_SIZE];
    uint32_t reply_serial;
} nova_voice_info;

nova_voice *nova_voice_new(const nova_voice_config *config);
void nova_voice_free(nova_voice *voice);
void nova_voice_connected(nova_voice *voice, int up);
void nova_voice_press(nova_voice *voice);
int nova_voice_start(nova_voice *voice);
/* Call only when protocol 1.16 and contiguous wake pre-roll are available. */
int nova_voice_start_wake(nova_voice *voice);
void nova_voice_mute(nova_voice *voice, int on);
void nova_voice_follow_up(nova_voice *voice, int on);
int nova_voice_follow_waiting(const nova_voice *voice);
int nova_voice_wake_turn(const nova_voice *voice);
/* This callback never sends; deferred replies are sent by nova_voice_tick. */
void nova_voice_message(nova_voice *voice, int type, const uint8_t *data, size_t len);
void nova_voice_mic(nova_voice *voice, const int16_t *samples, size_t count);
void nova_voice_end(nova_voice *voice, int heard);
/* Called on the voice task once the named stream drains or playback fails. */
void nova_voice_played(nova_voice *voice, uint32_t stream, int finished);
void nova_voice_tick(nova_voice *voice);
const nova_voice_info *nova_voice_status(const nova_voice *voice);

#endif
