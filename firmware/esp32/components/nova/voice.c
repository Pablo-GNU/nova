#include "nova/voice.h"
#include "nova/proto.h"
#include "nova/parse.h"
#include "nova/frame.h"
#include <string.h>
#include <stdlib.h>
#include <stdio.h>

struct nova_voice {
    nova_voice_config config;
    nova_voice_info info;
    int cancel_on_accept;
    int restart;
    int recording;
    int voice_set_pending;
    uint32_t stream_id;
    uint32_t sequence;
    uint64_t accept_started;
    uint64_t recording_started;
    uint64_t recording_limit;
    uint64_t thinking_started;
    uint64_t thinking_limit;
    int empty_transcript;
    int turn_finished;
    int has_turn_id;
    uint64_t turn_id;
    size_t frame_size;
    size_t fill;
    uint8_t samples[NOVA_FRAME_DEFAULT_MAX - NOVA_FRAME_HEADER_LEN];
    uint32_t pending_cancel;
    char request_id[27];
    nova_msg_t parsed;
};

static void set_state(nova_voice *voice, nova_voice_state state, nova_voice_reason reason)
{
    if (voice->info.state == state && voice->info.reason == reason) {
        return;
    }
    voice->info.state = state;
    voice->info.reason = reason;
    voice->config.changed(voice->config.ctx);
}

static void stop_mic(nova_voice *voice)
{
    voice->config.mic(voice->config.ctx, 0);
}

static void append_text(char *dst, size_t cap, const char *src)
{
    size_t used = strlen(dst);
    size_t available = cap - used - 1;
    size_t len = strlen(src);
    if (len > available) {
        len = available;
        while (len && ((unsigned char)src[len] & 0xc0) == 0x80) {
            --len;
        }
    }
    memcpy(dst + used, src, len);
    dst[used + len] = 0;
}

typedef enum { SEND_START, SEND_CANCEL, SEND_VOICE_SET } send_kind;

static int send_control(nova_voice *voice, send_kind kind, uint32_t stream)
{
    nova_env_t env = {0};
    char message[1024];
    int len;
    env.now_ms = voice->config.now(voice->config.ctx);
    env.node = voice->config.node;
    if (voice->config.random(voice->config.ctx, env.random, sizeof(env.random))) {
        return -1;
    }
    if (kind == SEND_START) {
        if (nova_ulid(voice->request_id, env.now_ms, env.random)) {
            return -1;
        }
        len = nova_build_listen_start(message, sizeof(message), &env, 30000);
    } else if (kind == SEND_CANCEL) {
        len = nova_build_listen_cancel(message, sizeof(message), &env, stream);
    } else {
        len = nova_build_voice_set(message, sizeof(message), &env, true);
    }
    if (len < 0) {
        return -1;
    }
    return voice->config.send(voice->config.ctx, 1, (const uint8_t *)message,
        (size_t)len) ? -2 : 0;
}

nova_voice *nova_voice_new(const nova_voice_config *config)
{
    if (!config || !config->send || !config->mic || !config->changed || !config->now ||
        !config->ticks_ms || !config->random || !config->node) {
        return NULL;
    }
    nova_voice *voice = calloc(1, sizeof(*voice));
    if (voice) {
        voice->config = *config;
    }
    return voice;
}

void nova_voice_free(nova_voice *voice)
{
    free(voice);
}

void nova_voice_connected(nova_voice *voice, int up)
{
    if (!voice) {
        return;
    }
    int was_connected = voice->info.state != NOVA_VOICE_OFFLINE;
    if (voice->recording) {
        stop_mic(voice);
    }
    voice->cancel_on_accept = 0;
    voice->restart = 0;
    voice->pending_cancel = 0;
    voice->voice_set_pending = !!up;
    voice->recording = 0;
    voice->stream_id = 0;
    voice->sequence = 0;
    voice->accept_started = 0;
    voice->recording_started = 0;
    voice->recording_limit = 0;
    voice->thinking_started = 0;
    voice->thinking_limit = 0;
    voice->empty_transcript = 0;
    voice->turn_finished = 0;
    voice->has_turn_id = 0;
    voice->turn_id = 0;
    voice->frame_size = 0;
    voice->fill = 0;
    memset(voice->request_id, 0, sizeof(voice->request_id));
    memset(voice->samples, 0, sizeof(voice->samples));
    memset(&voice->parsed, 0, sizeof(voice->parsed));
    memset(voice->info.transcript, 0, sizeof(voice->info.transcript));
    memset(voice->info.reply, 0, sizeof(voice->info.reply));
    nova_voice_reason reason = up ? NOVA_VOICE_REASON_NONE :
        was_connected ? NOVA_VOICE_REASON_CONNECTION_LOST : voice->info.reason;
    set_state(voice, up ? NOVA_VOICE_IDLE : NOVA_VOICE_OFFLINE, reason);
}

void nova_voice_press(nova_voice *voice)
{
    if (!voice) {
        return;
    }
    if (voice->info.state == NOVA_VOICE_THINKING) {
        set_state(voice, NOVA_VOICE_IDLE, NOVA_VOICE_REASON_NONE);
        return;
    }
    if (voice->recording) {
        voice->recording = 0;
        stop_mic(voice);
        int result = send_control(voice, SEND_CANCEL, voice->stream_id);
        set_state(voice, NOVA_VOICE_IDLE, result ? NOVA_VOICE_REASON_CORE_ERROR :
            NOVA_VOICE_REASON_NONE);
        return;
    }
    if (voice->info.state == NOVA_VOICE_LISTENING) {
        set_state(voice, NOVA_VOICE_IDLE, voice->info.reason);
        voice->cancel_on_accept = 1;
        return;
    }
    if (voice->info.state != NOVA_VOICE_IDLE) {
        return;
    }
    if (voice->cancel_on_accept || voice->pending_cancel) {
        voice->restart = 1;
        return;
    }
    voice->info.transcript[0] = 0;
    voice->info.reply[0] = 0;
    voice->stream_id = 0;
    voice->turn_finished = 0;
    voice->empty_transcript = 0;
    voice->has_turn_id = 0;
    voice->turn_id = 0;
    if (send_control(voice, SEND_START, 0)) {
        set_state(voice, voice->info.state, NOVA_VOICE_REASON_CORE_ERROR);
        return;
    }
    set_state(voice, NOVA_VOICE_LISTENING, NOVA_VOICE_REASON_NONE);
    voice->accept_started = voice->config.ticks_ms(voice->config.ctx);
}

void nova_voice_message(nova_voice *voice, int type, const uint8_t *data, size_t len)
{
    if (!voice || voice->info.state == NOVA_VOICE_OFFLINE || type != 1 || !data ||
        nova_parse((const char *)data, len, &voice->parsed)) {
        return;
    }
    const nova_msg_t *parsed = &voice->parsed;
    if (parsed->kind == NOVA_MSG_ERROR &&
        (voice->info.state == NOVA_VOICE_LISTENING ||
        voice->info.state == NOVA_VOICE_THINKING)) {
        char ref[32];
        snprintf(ref, sizeof(ref), "voice-%u", voice->stream_id);
        const char *error_ref = parsed->data.error.ref.present ?
            parsed->data.error.ref.value : parsed->has_ref ? parsed->ref : "";
        if ((!strcmp(error_ref, voice->request_id) && voice->request_id[0]) ||
            (voice->stream_id && !strcmp(error_ref, ref))) {
            if (voice->recording) {
                voice->recording = 0;
                stop_mic(voice);
            }
            set_state(voice, NOVA_VOICE_IDLE, NOVA_VOICE_REASON_CORE_ERROR);
        }
        return;
    }
    if (parsed->kind == NOVA_MSG_LISTEN_REJECT &&
        (voice->cancel_on_accept || voice->info.state == NOVA_VOICE_LISTENING) &&
        (!parsed->has_ref || !strcmp(parsed->ref, voice->request_id))) {
        int cancelled = voice->cancel_on_accept;
        voice->cancel_on_accept = 0;
        set_state(voice, NOVA_VOICE_IDLE, cancelled ? NOVA_VOICE_REASON_NONE :
            NOVA_VOICE_REASON_REJECTED);
        return;
    }
    if (parsed->kind == NOVA_MSG_TEXT_REPLY && voice->info.state == NOVA_VOICE_THINKING) {
        char ref[32];
        snprintf(ref, sizeof(ref), "voice-%u", voice->stream_id);
        if (strcmp(ref, parsed->data.text_reply.ref)) {
            return;
        }
        if (parsed->data.text_reply.turn_id.present) {
            voice->has_turn_id = 1;
            voice->turn_id = parsed->data.text_reply.turn_id.value;
        }
        if (parsed->data.text_reply.text.present) {
            if (!strcmp(parsed->data.text_reply.kind, "final")) {
                voice->info.reply[0] = 0;
            }
            if (!strcmp(parsed->data.text_reply.kind, "final") ||
                !strcmp(parsed->data.text_reply.kind, "delta")) {
                append_text(voice->info.reply, sizeof(voice->info.reply),
                    parsed->data.text_reply.text.value);
            }
        }
        voice->thinking_started = voice->config.ticks_ms(voice->config.ctx);
        voice->turn_finished = !strcmp(parsed->data.text_reply.kind, "final");
        voice->thinking_limit = voice->turn_finished ? 10000 : 180000;
        if (!strcmp(parsed->data.text_reply.kind, "error") ||
            (parsed->data.text_reply.aborted.present && parsed->data.text_reply.aborted.value)) {
            set_state(voice, NOVA_VOICE_IDLE, NOVA_VOICE_REASON_CORE_ERROR);
        }
        return;
    }
    if (parsed->kind == NOVA_MSG_TURN_EVENT && voice->info.state == NOVA_VOICE_THINKING) {
        char ref[32];
        snprintf(ref, sizeof(ref), "voice-%u", voice->stream_id);
        if (parsed->has_ref && !strcmp(parsed->ref, ref) &&
            !strcmp(parsed->data.turn_event.origin, voice->config.node)) {
            voice->turn_id = parsed->data.turn_event.turn_id;
            voice->has_turn_id = 1;
        }
        if (!voice->has_turn_id || voice->turn_id != parsed->data.turn_event.turn_id ||
            strcmp(parsed->data.turn_event.origin, voice->config.node)) {
            return;
        }
        const char *kind = parsed->data.turn_event.kind;
        if (!strcmp(kind, "error") || !strcmp(kind, "cancelled") ||
            (parsed->data.turn_event.aborted.present && parsed->data.turn_event.aborted.value)) {
            set_state(voice, NOVA_VOICE_IDLE, NOVA_VOICE_REASON_CORE_ERROR);
            return;
        }
        if (!strcmp(kind, "final") && parsed->data.turn_event.text.present) {
            voice->info.reply[0] = 0;
            append_text(voice->info.reply, sizeof(voice->info.reply),
                parsed->data.turn_event.text.value);
        }
        voice->thinking_started = voice->config.ticks_ms(voice->config.ctx);
        voice->turn_finished = !strcmp(kind, "final");
        voice->thinking_limit = voice->turn_finished ? 10000 : 180000;
        return;
    }
    if (parsed->kind == NOVA_MSG_TRANSCRIPT && voice->info.state == NOVA_VOICE_THINKING &&
        parsed->data.transcript.stream_id == voice->stream_id) {
        memcpy(voice->info.transcript, parsed->data.transcript.text,
            sizeof(voice->info.transcript));
        if (parsed->data.transcript.final_) {
            voice->empty_transcript = !parsed->data.transcript.text[0];
            voice->thinking_started = voice->config.ticks_ms(voice->config.ctx);
            voice->thinking_limit = voice->empty_transcript ? 3000 : 180000;
        }
        return;
    }
    if (parsed->kind == NOVA_MSG_LISTEN_END &&
        voice->info.state == NOVA_VOICE_THINKING &&
        parsed->data.listen_end.stream_id == voice->stream_id &&
        !strcmp(parsed->data.listen_end.reason, "error")) {
        set_state(voice, NOVA_VOICE_IDLE, NOVA_VOICE_REASON_CORE_ERROR);
        return;
    }
    if (parsed->kind == NOVA_MSG_LISTEN_END && voice->recording &&
        parsed->data.listen_end.stream_id == voice->stream_id) {
        voice->recording = 0;
        stop_mic(voice);
        if (!strcmp(parsed->data.listen_end.reason, "limit")) {
            set_state(voice, NOVA_VOICE_THINKING, voice->info.reason);
            voice->thinking_started = voice->config.ticks_ms(voice->config.ctx);
            voice->thinking_limit = 60000;
            voice->empty_transcript = 0;
        } else {
            nova_voice_reason reason = !strcmp(parsed->data.listen_end.reason, "error") ?
                NOVA_VOICE_REASON_CORE_ERROR : voice->info.reason;
            set_state(voice, NOVA_VOICE_IDLE, reason);
        }
        return;
    }
    if (parsed->kind != NOVA_MSG_LISTEN_ACCEPT) {
        return;
    }
    if ((parsed->has_ref && strcmp(parsed->ref, voice->request_id)) ||
        (!voice->cancel_on_accept &&
        (voice->info.state != NOVA_VOICE_LISTENING || voice->recording))) {
        voice->pending_cancel = parsed->data.listen_accept.stream_id;
        return;
    }
    if (voice->cancel_on_accept) {
        voice->cancel_on_accept = 0;
        voice->pending_cancel = parsed->data.listen_accept.stream_id;
        return;
    }
    if (voice->info.state != NOVA_VOICE_LISTENING || voice->recording) {
        return;
    }
    if (strcmp(parsed->data.listen_accept.codec, "pcm16") ||
        parsed->data.listen_accept.sample_rate != 16000 ||
        !parsed->data.listen_accept.frame_ms || parsed->data.listen_accept.frame_ms > 127) {
        voice->pending_cancel = parsed->data.listen_accept.stream_id;
        set_state(voice, NOVA_VOICE_IDLE, NOVA_VOICE_REASON_CORE_ERROR);
        return;
    }
    voice->stream_id = parsed->data.listen_accept.stream_id;
    voice->sequence = 0;
    voice->fill = 0;
    voice->frame_size = (size_t)parsed->data.listen_accept.frame_ms * 32;
    voice->recording_started = voice->config.ticks_ms(voice->config.ctx);
    voice->recording_limit = (uint64_t)parsed->data.listen_accept.max_secs * 1000 + 500;
    voice->recording = 1;
    voice->config.mic(voice->config.ctx, 1);
}

static int send_frame(nova_voice *voice, int last)
{
    uint8_t bytes[NOVA_FRAME_DEFAULT_MAX];
    size_t len;
    nova_frame_t frame = {0};
    frame.kind = 1;
    frame.last = last;
    frame.stream_id = voice->stream_id;
    frame.seq = voice->sequence;
    frame.payload = voice->samples;
    frame.payload_len = voice->fill;
    if (nova_frame_encode(&frame, bytes, sizeof(bytes), sizeof(bytes), &len) ||
        voice->config.send(voice->config.ctx, 2, bytes, len)) {
        return -1;
    }
    voice->fill = 0;
    ++voice->sequence;
    return 0;
}

void nova_voice_mic(nova_voice *voice, const int16_t *samples, size_t count)
{
    if (!voice || !voice->recording || (!samples && count)) {
        return;
    }
    for (size_t i = 0; i < count; ++i) {
        if (voice->fill == voice->frame_size && send_frame(voice, 0)) {
            voice->recording = 0;
            stop_mic(voice);
            set_state(voice, NOVA_VOICE_IDLE, NOVA_VOICE_REASON_CORE_ERROR);
            return;
        }
        uint16_t sample = (uint16_t)samples[i];
        voice->samples[voice->fill++] = (uint8_t)sample;
        voice->samples[voice->fill++] = (uint8_t)(sample >> 8);
    }
}

void nova_voice_end(nova_voice *voice, int heard)
{
    if (!voice || !voice->recording) {
        return;
    }
    voice->recording = 0;
    stop_mic(voice);
    if (heard) {
        if (send_frame(voice, 1)) {
            set_state(voice, NOVA_VOICE_IDLE, NOVA_VOICE_REASON_CORE_ERROR);
            return;
        }
        set_state(voice, NOVA_VOICE_THINKING, voice->info.reason);
        voice->thinking_started = voice->config.ticks_ms(voice->config.ctx);
        voice->thinking_limit = 60000;
        voice->empty_transcript = 0;
        return;
    }
    int result = send_control(voice, SEND_CANCEL, voice->stream_id);
    set_state(voice, NOVA_VOICE_IDLE, result ? NOVA_VOICE_REASON_CORE_ERROR :
        NOVA_VOICE_REASON_NOTHING_HEARD);
}

void nova_voice_tick(nova_voice *voice)
{
    if (voice && !voice->recording &&
        (voice->info.state == NOVA_VOICE_LISTENING || voice->cancel_on_accept) &&
        voice->config.ticks_ms(voice->config.ctx) - voice->accept_started >= 10000) {
        voice->cancel_on_accept = 0;
        set_state(voice, NOVA_VOICE_IDLE, NOVA_VOICE_REASON_TIMEOUT);
        if (voice->restart) {
            voice->restart = 0;
            nova_voice_press(voice);
        }
    }
    if (voice && voice->recording && voice->config.ticks_ms(voice->config.ctx) -
        voice->recording_started >= voice->recording_limit) {
        nova_voice_end(voice, 1);
    }
    if (voice && voice->info.state == NOVA_VOICE_THINKING &&
        voice->config.ticks_ms(voice->config.ctx) - voice->thinking_started >=
        voice->thinking_limit) {
        nova_voice_reason reason = voice->empty_transcript ? NOVA_VOICE_REASON_NOTHING_HEARD :
            voice->turn_finished ? NOVA_VOICE_REASON_NONE : NOVA_VOICE_REASON_TIMEOUT;
        set_state(voice, NOVA_VOICE_IDLE, reason);
    }
    if (!voice) {
        return;
    }
    if (!voice->pending_cancel && !voice->voice_set_pending) {
        if (voice->restart && !voice->cancel_on_accept) {
            voice->restart = 0;
            nova_voice_press(voice);
        }
        return;
    }
    if (voice->voice_set_pending) {
        int result = send_control(voice, SEND_VOICE_SET, 0);
        if (result == -1) {
            return;
        }
        voice->voice_set_pending = 0;
        if (result) {
            set_state(voice, voice->info.state, NOVA_VOICE_REASON_CORE_ERROR);
            return;
        }
        if (!voice->pending_cancel) {
            if (voice->restart && !voice->cancel_on_accept) {
                voice->restart = 0;
                nova_voice_press(voice);
            }
            return;
        }
    }
    uint32_t pending = voice->pending_cancel;
    int result = send_control(voice, SEND_CANCEL, pending);
    if (result == -1) {
        return;
    }
    voice->pending_cancel = 0;
    if (result) {
        voice->restart = 0;
        set_state(voice, voice->info.state, NOVA_VOICE_REASON_CORE_ERROR);
        return;
    }
    if (voice->restart) {
        voice->restart = 0;
        nova_voice_press(voice);
    }
}

const nova_voice_info *nova_voice_status(const nova_voice *voice)
{
    return voice ? &voice->info : NULL;
}
