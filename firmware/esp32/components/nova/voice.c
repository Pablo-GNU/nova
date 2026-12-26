#include "nova/voice.h"
#include <inttypes.h>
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
    int pending_start;
    int wake_turn;
    int follow_enabled;
    int follow_wait;
    unsigned follow_count;
    uint64_t follow_started;
    int follow_turn;
    int speak_has_audio;
    int recording;
    uint32_t stream_id;
    uint32_t speak_id;
    uint64_t speak_turn_id;
    uint32_t drain_id;
    nova_stream_t speak_frames;
    int16_t speak_samples[320];
    int speak_ended;
    int speak_received_end;
    int speak_drained;
    uint64_t speak_progress_ms;
    uint64_t speak_drain_ms;
    uint64_t prior_drain_ms;
    /* Core has one active stream of each kind; a newer cancel supersedes the older.
     * Playback drains in order, and core ignores done after end, so the newest done wins. */
    uint32_t voice_set_pending;
    uint32_t pending_cancel;
    uint32_t pending_speak_cancel;
    uint32_t pending_speak_done;
    uint32_t sequence;
    uint64_t accept_started;
    uint64_t recording_started;
    uint64_t recording_limit;
    uint64_t thinking_started;
    uint64_t thinking_limit;
    int empty_transcript;
    int final_transcript;
    int turn_identified;
    int turn_open;
    int notice_final_wait;
    int pending_turn_error;
    int turn_finished;
    int has_turn_id;
    uint64_t turn_id;
    int dismissed_turn;
    int dismissed_turn_known;
    uint64_t dismissed_turn_id;
    size_t frame_size;
    size_t fill;
    uint8_t samples[NOVA_FRAME_DEFAULT_MAX - NOVA_FRAME_HEADER_LEN];
    char request_id[27];
    char listen_cancel_request[27];
    char speak_cancel_request[27];
    nova_msg_t parsed;
};

static void set_state(nova_voice *voice, nova_voice_state state, nova_voice_reason reason)
{
    int notice = state == NOVA_VOICE_SPEAKING && voice->speak_turn_id == 0;
    if (state == NOVA_VOICE_IDLE || state == NOVA_VOICE_OFFLINE) {
        voice->wake_turn = 0;
    }
    if (voice->info.state == state && voice->info.reason == reason &&
        voice->info.notice == notice) {
        return;
    }
    voice->info.state = state;
    voice->info.reason = reason;
    voice->info.notice = notice;
    if (state != NOVA_VOICE_IDLE || reason != NOVA_VOICE_REASON_NONE) {
        voice->follow_wait = 0;
    }
    if (state != NOVA_VOICE_LISTENING) {
        voice->info.follow_up = 0;
    }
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

typedef enum { SEND_START, SEND_CANCEL, SEND_VOICE_SET, SEND_SPEAK_CANCEL,
    SEND_SPEAK_DONE } send_kind;

static int send_control(nova_voice *voice, send_kind kind, uint32_t stream)
{
    nova_env_t env = {0};
    char message[1024];
    char cancel_id[27];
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
        len = voice->wake_turn ?
            nova_build_listen_start_wake(message, sizeof(message), &env, 30000) :
            nova_build_listen_start(message, sizeof(message), &env, 30000);
    } else if (kind == SEND_CANCEL) {
        len = nova_build_listen_cancel(message, sizeof(message), &env, stream);
    } else if (kind == SEND_SPEAK_CANCEL) {
        len = nova_build_speak_cancel(message, sizeof(message), &env, stream);
    } else if (kind == SEND_SPEAK_DONE) {
        len = nova_build_speak_done(message, sizeof(message), &env, stream);
    } else {
        len = nova_build_voice_set(message, sizeof(message), &env, true);
    }
    if (len < 0) {
        return -1;
    }
    if ((kind == SEND_CANCEL || kind == SEND_SPEAK_CANCEL) &&
        nova_ulid(cancel_id, env.now_ms, env.random)) {
        return -1;
    }
    if (voice->config.send(voice->config.ctx, 1, (const uint8_t *)message, (size_t)len)) {
        return -2;
    }
    if (kind == SEND_CANCEL) {
        memcpy(voice->listen_cancel_request, cancel_id, sizeof(cancel_id));
    } else if (kind == SEND_SPEAK_CANCEL) {
        memcpy(voice->speak_cancel_request, cancel_id, sizeof(cancel_id));
    }
    return 0;
}

nova_voice *nova_voice_new(const nova_voice_config *config)
{
    if (!config || !config->send || !config->mic || !config->changed || !config->now ||
        !config->ticks_ms || !config->random || !config->node || !config->play_start ||
        !config->play || !config->play_end || !config->play_stop) {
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
    if (voice->info.state == NOVA_VOICE_SPEAKING) {
        voice->config.play_stop(voice->config.ctx);
    }
    if (voice->recording) {
        stop_mic(voice);
    }
    voice->cancel_on_accept = 0;
    voice->restart = 0;
    voice->pending_start = 0;
    voice->wake_turn = 0;
    voice->follow_wait = 0;
    voice->follow_count = 0;
    voice->follow_turn = 0;
    voice->pending_cancel = 0;
    voice->pending_speak_cancel = 0;
    voice->pending_speak_done = 0;
    voice->speak_id = 0;
    voice->speak_turn_id = 0;
    voice->speak_ended = 0;
    voice->speak_received_end = 0;
    voice->speak_drained = 0;
    voice->speak_progress_ms = 0;
    voice->speak_drain_ms = 0;
    voice->prior_drain_ms = 0;
    voice->drain_id = 0;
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
    voice->final_transcript = 0;
    voice->turn_identified = 0;
    voice->turn_open = 0;
    voice->notice_final_wait = 0;
    voice->pending_turn_error = 0;
    voice->turn_finished = 0;
    voice->has_turn_id = 0;
    voice->turn_id = 0;
    voice->dismissed_turn = 0;
    voice->dismissed_turn_known = 0;
    voice->dismissed_turn_id = 0;
    voice->frame_size = 0;
    voice->fill = 0;
    memset(voice->request_id, 0, sizeof(voice->request_id));
    memset(voice->listen_cancel_request, 0, sizeof(voice->listen_cancel_request));
    memset(voice->speak_cancel_request, 0, sizeof(voice->speak_cancel_request));
    memset(voice->samples, 0, sizeof(voice->samples));
    memset(&voice->parsed, 0, sizeof(voice->parsed));
    memset(voice->info.transcript, 0, sizeof(voice->info.transcript));
    memset(voice->info.reply, 0, sizeof(voice->info.reply));
    nova_voice_reason reason = up ? NOVA_VOICE_REASON_NONE :
        was_connected ? NOVA_VOICE_REASON_CONNECTION_LOST : voice->info.reason;
    set_state(voice, up ? NOVA_VOICE_IDLE : NOVA_VOICE_OFFLINE, reason);
}

static void interrupt_for_listen(nova_voice *voice)
{
    voice->turn_open = 0;
    voice->notice_final_wait = 0;
    voice->pending_turn_error = 0;
    voice->config.play_stop(voice->config.ctx);
    if (!voice->speak_received_end) {
        voice->pending_speak_cancel = voice->speak_id;
    }
    voice->drain_id = 0;
    voice->restart = !voice->info.muted;
    set_state(voice, NOVA_VOICE_IDLE, NOVA_VOICE_REASON_NONE);
}

static void prepare_listen(nova_voice *voice)
{
    voice->info.recording_limit_reached = 0;
    voice->wake_turn = 0;
    voice->info.transcript[0] = 0;
    voice->info.reply[0] = 0;
    voice->info.reply_serial++;
    voice->stream_id = 0;
    voice->turn_open = 0;
    voice->notice_final_wait = 0;
    voice->pending_turn_error = 0;
    voice->turn_finished = 0;
    voice->empty_transcript = 0;
    voice->final_transcript = 0;
    voice->turn_identified = 0;
    voice->has_turn_id = 0;
    voice->turn_id = 0;
    voice->dismissed_turn = 0;
}

static void begin_listen(nova_voice *voice, int follow)
{
    voice->restart = 0;
    voice->follow_turn = 0;
    prepare_listen(voice);
    if (send_control(voice, SEND_START, 0)) {
        set_state(voice, voice->info.state, NOVA_VOICE_REASON_CORE_ERROR);
        return;
    }
    voice->follow_turn = follow;
    voice->info.follow_up = follow;
    if (follow) {
        ++voice->follow_count;
    }
    set_state(voice, NOVA_VOICE_LISTENING, NOVA_VOICE_REASON_NONE);
    voice->accept_started = voice->config.ticks_ms(voice->config.ctx);
}

void nova_voice_press(nova_voice *voice)
{
    if (!voice) {
        return;
    }
    voice->follow_wait = 0;
    voice->follow_count = 0;
    if (voice->info.state == NOVA_VOICE_SPEAKING) {
        interrupt_for_listen(voice);
        return;
    }
    if (voice->info.state == NOVA_VOICE_THINKING) {
        voice->turn_open = 0;
        voice->dismissed_turn = 1;
        voice->dismissed_turn_known = voice->has_turn_id;
        voice->dismissed_turn_id = voice->turn_id;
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
        if (voice->pending_start) {
            voice->pending_start = 0;
            return;
        }
        voice->cancel_on_accept = 1;
        return;
    }
    if (voice->info.state != NOVA_VOICE_IDLE || voice->info.muted) {
        return;
    }
    if (voice->restart || voice->cancel_on_accept || voice->pending_cancel ||
        voice->pending_speak_cancel) {
        voice->restart = 1;
        return;
    }
    begin_listen(voice, 0);
}

static int start_external(nova_voice *voice, int wake)
{
    if (!voice || voice->info.muted || voice->info.state != NOVA_VOICE_IDLE ||
        voice->restart || voice->cancel_on_accept || voice->pending_cancel ||
        voice->pending_speak_cancel) {
        return 0;
    }
    voice->follow_wait = 0;
    voice->follow_count = 0;
    voice->follow_turn = 0;
    voice->pending_start = 1;
    prepare_listen(voice);
    voice->wake_turn = wake;
    set_state(voice, NOVA_VOICE_LISTENING, NOVA_VOICE_REASON_NONE);
    return 1;
}

int nova_voice_start(nova_voice *voice)
{
    return start_external(voice, 0);
}

int nova_voice_start_wake(nova_voice *voice)
{
    return start_external(voice, 1);
}

void nova_voice_mute(nova_voice *voice, int on)
{
    if (!voice || voice->info.muted == !!on) {
        return;
    }
    voice->info.muted = !!on;
    if (on) {
        voice->follow_wait = 0;
        voice->restart = 0;
        if (voice->info.state == NOVA_VOICE_LISTENING) {
            nova_voice_press(voice);
        }
    }
    voice->config.changed(voice->config.ctx);
}

void nova_voice_follow_up(nova_voice *voice, int on)
{
    if (!voice) {
        return;
    }
    voice->follow_enabled = !!on;
    if (!on) {
        voice->follow_wait = 0;
    }
}

static void handle_speak_start(nova_voice *voice, const nova_msg_t *parsed)
{
    voice->follow_wait = 0;
    if (voice->info.state == NOVA_VOICE_LISTENING ||
        (voice->dismissed_turn && parsed->data.speak_start.turn_id &&
        (!voice->dismissed_turn_known ||
        voice->dismissed_turn_id == parsed->data.speak_start.turn_id))) {
        voice->pending_speak_cancel = parsed->data.speak_start.stream_id;
        return;
    }
    if (strcmp(parsed->data.speak_start.codec, "pcm16") ||
        parsed->data.speak_start.sample_rate != 16000) {
        if (voice->info.state == NOVA_VOICE_SPEAKING) {
            voice->config.play_stop(voice->config.ctx);
            voice->drain_id = 0;
        }
        voice->pending_speak_cancel = parsed->data.speak_start.stream_id;
        voice->turn_open = 0;
        voice->notice_final_wait = 0;
        voice->pending_turn_error = 0;
        set_state(voice, NOVA_VOICE_IDLE, NOVA_VOICE_REASON_CORE_ERROR);
        return;
    }
    if (voice->info.state == NOVA_VOICE_SPEAKING && voice->speak_received_end) {
        if (!voice->speak_drained) {
            voice->drain_id = voice->speak_id;
            voice->prior_drain_ms = voice->speak_drain_ms;
        }
    } else if (voice->info.state != NOVA_VOICE_IDLE &&
        voice->info.state != NOVA_VOICE_THINKING) {
        return;
    }
    voice->notice_final_wait = parsed->data.speak_start.turn_id == 0 &&
        voice->info.state == NOVA_VOICE_THINKING && voice->turn_finished;
    voice->speak_id = parsed->data.speak_start.stream_id;
    voice->speak_turn_id = parsed->data.speak_start.turn_id;
    voice->speak_ended = 0;
    voice->speak_received_end = 0;
    voice->speak_drained = 0;
    voice->speak_has_audio = 0;
    voice->speak_progress_ms = voice->config.ticks_ms(voice->config.ctx);
    voice->speak_drain_ms = 0;
    nova_stream_init(&voice->speak_frames, voice->speak_id);
    if (!voice->speak_turn_id) {
        voice->info.reply_serial++;
    }
    if (!voice->info.reply[0] && (voice->speak_turn_id || !voice->turn_open)) {
        append_text(voice->info.reply, sizeof(voice->info.reply), parsed->data.speak_start.text);
    }
    voice->config.play_start(voice->config.ctx, voice->speak_id);
    set_state(voice, NOVA_VOICE_SPEAKING, NOVA_VOICE_REASON_NONE);
}

static void speech_drained(nova_voice *voice)
{
    if (!voice->speak_turn_id && voice->final_transcript && !voice->has_turn_id &&
        !voice->turn_identified && !voice->pending_turn_error) {
        voice->turn_open = 0;
    }
    if (voice->pending_turn_error) {
        voice->pending_turn_error = 0;
        set_state(voice, NOVA_VOICE_IDLE, NOVA_VOICE_REASON_CORE_ERROR);
    } else if (voice->turn_open || voice->notice_final_wait) {
        voice->thinking_started = voice->config.ticks_ms(voice->config.ctx);
        if (voice->notice_final_wait) {
            voice->thinking_limit = 10000;
        }
        voice->notice_final_wait = 0;
        set_state(voice, NOVA_VOICE_THINKING, NOVA_VOICE_REASON_NONE);
    } else {
        set_state(voice, NOVA_VOICE_IDLE, NOVA_VOICE_REASON_NONE);
        if (voice->follow_enabled && !voice->info.muted && voice->speak_turn_id &&
            voice->has_turn_id && voice->turn_id == voice->speak_turn_id &&
            voice->speak_received_end && voice->speak_drained && voice->speak_has_audio &&
            voice->follow_count < 10) {
            voice->follow_wait = 1;
            voice->follow_started = voice->config.ticks_ms(voice->config.ctx);
        }
    }
}

static void handle_speak_end(nova_voice *voice, const nova_msg_t *parsed)
{
    if (voice->info.state != NOVA_VOICE_SPEAKING ||
        parsed->data.speak_end.stream_id != voice->speak_id) {
        return;
    }
    if (parsed->data.speak_end.reason.present &&
        (!strcmp(parsed->data.speak_end.reason.value, "cancelled") ||
        !strcmp(parsed->data.speak_end.reason.value, "superseded") ||
        !strcmp(parsed->data.speak_end.reason.value, "error"))) {
        int error = !strcmp(parsed->data.speak_end.reason.value, "error");
        voice->config.play_stop(voice->config.ctx);
        voice->drain_id = 0;
        voice->pending_speak_done = 0;
        if (!voice->speak_turn_id &&
            (voice->turn_open || voice->notice_final_wait || voice->pending_turn_error)) {
            speech_drained(voice);
        } else {
            int turn_error = voice->pending_turn_error;
            voice->turn_open = 0;
            voice->notice_final_wait = 0;
            voice->pending_turn_error = 0;
            set_state(voice, NOVA_VOICE_IDLE, error || turn_error ?
                NOVA_VOICE_REASON_CORE_ERROR : NOVA_VOICE_REASON_NONE);
        }
        return;
    }
    voice->speak_received_end = 1;
    voice->speak_progress_ms = voice->config.ticks_ms(voice->config.ctx);
    if (!voice->speak_ended) {
        voice->speak_ended = 1;
        voice->speak_drain_ms = voice->speak_progress_ms;
        voice->config.play_end(voice->config.ctx);
    }
    if (voice->speak_drained) {
        voice->pending_speak_done = voice->speak_id;
        if (!voice->drain_id) {
            speech_drained(voice);
        }
    }
}

static void handle_speak_frame(nova_voice *voice, const uint8_t *data, size_t len)
{
    nova_frame_t frame;
    if (voice->info.state != NOVA_VOICE_SPEAKING || voice->speak_received_end ||
        nova_frame_decode(data, len, 650, &frame) || frame.stream_id != voice->speak_id ||
        frame.kind != 1) {
        return;
    }
    if (nova_stream_frame(&voice->speak_frames, &frame)) {
        voice->config.play_stop(voice->config.ctx);
        voice->drain_id = 0;
        voice->pending_speak_cancel = voice->speak_id;
        voice->turn_open = 0;
        voice->notice_final_wait = 0;
        voice->pending_turn_error = 0;
        set_state(voice, NOVA_VOICE_IDLE, NOVA_VOICE_REASON_CORE_ERROR);
        return;
    }
    for (size_t i = 0; i < frame.payload_len / 2; ++i) {
        unsigned sample = frame.payload[2 * i] | ((unsigned)frame.payload[2 * i + 1] << 8);
        voice->speak_samples[i] = (int16_t)(sample < 32768 ? (int)sample : (int)sample - 65536);
    }
    voice->speak_progress_ms = voice->config.ticks_ms(voice->config.ctx);
    if (frame.payload_len) {
        voice->speak_has_audio = 1;
        voice->config.play(voice->config.ctx, voice->speak_samples, frame.payload_len / 2);
    }
    if (frame.last) {
        voice->speak_ended = 1;
        voice->speak_drain_ms = voice->speak_progress_ms;
        voice->config.play_end(voice->config.ctx);
    }
}

static void fail_turn(nova_voice *voice)
{
    voice->wake_turn = 0;
    voice->turn_open = 0;
    voice->notice_final_wait = 0;
    voice->turn_finished = 0;
    voice->empty_transcript = 0;
    if (voice->info.state == NOVA_VOICE_SPEAKING) {
        voice->pending_turn_error = 1;
    } else {
        set_state(voice, NOVA_VOICE_IDLE, NOVA_VOICE_REASON_CORE_ERROR);
    }
}

static void handle_error(nova_voice *voice, const nova_msg_t *parsed)
{
    if (parsed->kind == NOVA_MSG_ERROR && voice->cancel_on_accept) {
        const char *ref = parsed->data.error.ref.present ? parsed->data.error.ref.value :
            parsed->has_ref ? parsed->ref : "";
        if (!strcmp(ref, voice->request_id)) {
            voice->cancel_on_accept = 0;
            return;
        }
    }
    const char *cancel_ref = parsed->data.error.ref.present ? parsed->data.error.ref.value :
        parsed->has_ref ? parsed->ref : "";
    if (!strcmp(parsed->data.error.code, "not_found") && cancel_ref[0] &&
        (!strcmp(cancel_ref, voice->listen_cancel_request) ||
        !strcmp(cancel_ref, voice->speak_cancel_request))) {
        return;
    }
    if (voice->follow_wait && voice->info.state == NOVA_VOICE_IDLE) {
        char ref[32];
        snprintf(ref, sizeof(ref), "voice-%" PRIu32, voice->stream_id);
        if ((voice->request_id[0] && !strcmp(cancel_ref, voice->request_id)) ||
            (voice->stream_id && !strcmp(cancel_ref, ref))) {
            voice->follow_wait = 0;
            set_state(voice, NOVA_VOICE_IDLE, NOVA_VOICE_REASON_CORE_ERROR);
            return;
        }
    }
    if (parsed->kind == NOVA_MSG_ERROR &&
        (voice->info.state == NOVA_VOICE_LISTENING ||
        voice->info.state == NOVA_VOICE_THINKING ||
        (voice->info.state == NOVA_VOICE_SPEAKING && voice->turn_open))) {
        char ref[32];
        snprintf(ref, sizeof(ref), "voice-%" PRIu32, voice->stream_id);
        const char *error_ref = parsed->data.error.ref.present ?
            parsed->data.error.ref.value : parsed->has_ref ? parsed->ref : "";
        if ((!strcmp(error_ref, voice->request_id) && voice->request_id[0]) ||
            (voice->stream_id && !strcmp(error_ref, ref))) {
            if (voice->recording) {
                voice->recording = 0;
                stop_mic(voice);
            }
            fail_turn(voice);
        }
        return;
    }
}

static void handle_listen_reject(nova_voice *voice, const nova_msg_t *parsed)
{
    if (parsed->kind == NOVA_MSG_LISTEN_REJECT &&
        (voice->cancel_on_accept || voice->info.state == NOVA_VOICE_LISTENING) &&
        (!parsed->has_ref || !strcmp(parsed->ref, voice->request_id))) {
        int cancelled = voice->cancel_on_accept;
        voice->cancel_on_accept = 0;
        if (!cancelled) {
            set_state(voice, NOVA_VOICE_IDLE, voice->follow_turn ?
                NOVA_VOICE_REASON_NONE : NOVA_VOICE_REASON_REJECTED);
        }
        return;
    }
}

static void handle_text_reply(nova_voice *voice, const nova_msg_t *parsed)
{
    if (parsed->kind == NOVA_MSG_TEXT_REPLY &&
        (voice->info.state == NOVA_VOICE_THINKING ||
        voice->info.state == NOVA_VOICE_SPEAKING)) {
        char ref[32];
        snprintf(ref, sizeof(ref), "voice-%" PRIu32, voice->stream_id);
        if (strcmp(ref, parsed->data.text_reply.ref)) {
            return;
        }
        voice->turn_identified = 1;
        if (parsed->data.text_reply.turn_id.present) {
            voice->has_turn_id = 1;
            voice->turn_id = parsed->data.text_reply.turn_id.value;
        }
        if (parsed->data.text_reply.text.present) {
            if (!strcmp(parsed->data.text_reply.kind, "final")) {
                voice->info.reply[0] = 0;
                voice->info.reply_serial++;
            }
            if (!strcmp(parsed->data.text_reply.kind, "final") ||
                !strcmp(parsed->data.text_reply.kind, "delta")) {
                append_text(voice->info.reply, sizeof(voice->info.reply),
                    parsed->data.text_reply.text.value);
            }
        }
        if (!strcmp(parsed->data.text_reply.kind, "error") ||
            (parsed->data.text_reply.aborted.present && parsed->data.text_reply.aborted.value)) {
            fail_turn(voice);
            return;
        }
        voice->thinking_started = voice->config.ticks_ms(voice->config.ctx);
        voice->turn_finished = !strcmp(parsed->data.text_reply.kind, "final");
        if (voice->turn_finished) {
            voice->wake_turn = 0;
            if (voice->info.state == NOVA_VOICE_SPEAKING && !voice->speak_turn_id &&
                voice->turn_open) {
                voice->notice_final_wait = 1;
            }
            voice->turn_open = 0;
            voice->empty_transcript = 0;
        }
        voice->thinking_limit = voice->turn_finished ? 10000 : 180000;
        return;
    }
}

static void handle_turn_event(nova_voice *voice, const nova_msg_t *parsed)
{
    if (parsed->kind == NOVA_MSG_TURN_EVENT &&
        (voice->info.state == NOVA_VOICE_THINKING ||
        voice->info.state == NOVA_VOICE_SPEAKING)) {
        char ref[32];
        snprintf(ref, sizeof(ref), "voice-%" PRIu32, voice->stream_id);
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
            fail_turn(voice);
            return;
        }
        if (!strcmp(kind, "final") && parsed->data.turn_event.text.present) {
            voice->info.reply[0] = 0;
            voice->info.reply_serial++;
            append_text(voice->info.reply, sizeof(voice->info.reply),
                parsed->data.turn_event.text.value);
        }
        voice->thinking_started = voice->config.ticks_ms(voice->config.ctx);
        voice->turn_finished = !strcmp(kind, "final");
        if (voice->turn_finished) {
            voice->wake_turn = 0;
            if (voice->info.state == NOVA_VOICE_SPEAKING && !voice->speak_turn_id &&
                voice->turn_open) {
                voice->notice_final_wait = 1;
            }
            voice->turn_open = 0;
            voice->empty_transcript = 0;
        }
        voice->thinking_limit = voice->turn_finished ? 10000 : 180000;
        return;
    }
}

static void handle_transcript(nova_voice *voice, const nova_msg_t *parsed)
{
    if (parsed->kind == NOVA_MSG_TRANSCRIPT && voice->turn_open &&
        (voice->info.state == NOVA_VOICE_THINKING ||
        voice->info.state == NOVA_VOICE_SPEAKING) &&
        parsed->data.transcript.stream_id == voice->stream_id) {
        memcpy(voice->info.transcript, parsed->data.transcript.text,
            sizeof(voice->info.transcript));
        if (parsed->data.transcript.final_) {
            voice->final_transcript = 1;
            voice->empty_transcript = !parsed->data.transcript.text[0];
            voice->thinking_started = voice->config.ticks_ms(voice->config.ctx);
            voice->thinking_limit = voice->empty_transcript ? 3000 : 180000;
        }
        return;
    }
}

static void handle_listen_end(nova_voice *voice, const nova_msg_t *parsed)
{
    if (voice->wake_turn && (voice->recording || voice->turn_open) &&
        parsed->data.listen_end.stream_id == voice->stream_id &&
        !strcmp(parsed->data.listen_end.reason, "cancelled") &&
        (voice->info.state == NOVA_VOICE_LISTENING ||
         voice->info.state == NOVA_VOICE_THINKING)) {
        if (voice->recording) {
            voice->recording = 0;
            stop_mic(voice);
        }
        voice->turn_open = 0;
        voice->notice_final_wait = 0;
        voice->follow_wait = 0;
        set_state(voice, NOVA_VOICE_IDLE, NOVA_VOICE_REASON_NONE);
        return;
    }
    if (voice->turn_open && parsed->data.listen_end.stream_id == voice->stream_id &&
        !strcmp(parsed->data.listen_end.reason, "cancelled")) {
        voice->wake_turn = 0;
        voice->turn_open = 0;
        voice->notice_final_wait = 0;
        if (voice->info.state == NOVA_VOICE_THINKING) {
            set_state(voice, NOVA_VOICE_IDLE, NOVA_VOICE_REASON_NONE);
        }
        return;
    }
    if (voice->turn_open && voice->info.state == NOVA_VOICE_SPEAKING &&
        parsed->data.listen_end.stream_id == voice->stream_id &&
        !strcmp(parsed->data.listen_end.reason, "error")) {
        voice->wake_turn = 0;
        voice->turn_open = 0;
        voice->notice_final_wait = 0;
        voice->pending_turn_error = 1;
        return;
    }
    if (parsed->kind == NOVA_MSG_LISTEN_END &&
        voice->info.state == NOVA_VOICE_THINKING &&
        parsed->data.listen_end.stream_id == voice->stream_id &&
        !strcmp(parsed->data.listen_end.reason, "error")) {
        voice->turn_open = 0;
        set_state(voice, NOVA_VOICE_IDLE, NOVA_VOICE_REASON_CORE_ERROR);
        return;
    }
    if (parsed->kind == NOVA_MSG_LISTEN_END && voice->recording &&
        parsed->data.listen_end.stream_id == voice->stream_id) {
        voice->recording = 0;
        stop_mic(voice);
        if (!strcmp(parsed->data.listen_end.reason, "limit")) {
            voice->info.recording_limit_reached = 1;
            voice->turn_open = 1;
            set_state(voice, NOVA_VOICE_THINKING, voice->info.reason);
            voice->thinking_started = voice->config.ticks_ms(voice->config.ctx);
            voice->thinking_limit = 60000;
            voice->empty_transcript = 0;
        } else {
            voice->turn_open = 0;
            nova_voice_reason reason = !strcmp(parsed->data.listen_end.reason, "error") ?
                NOVA_VOICE_REASON_CORE_ERROR : voice->info.reason;
            set_state(voice, NOVA_VOICE_IDLE, reason);
        }
        return;
    }
}

static void handle_listen_accept(nova_voice *voice, const nova_msg_t *parsed)
{
    if (parsed->kind != NOVA_MSG_LISTEN_ACCEPT) {
        return;
    }
    if (voice->pending_start) {
        voice->pending_cancel = parsed->data.listen_accept.stream_id;
        return;
    }
    if ((parsed->has_ref && strcmp(parsed->ref, voice->request_id)) ||
        (!voice->cancel_on_accept &&
        (voice->info.state != NOVA_VOICE_LISTENING || voice->recording))) {
        voice->pending_cancel = parsed->data.listen_accept.stream_id;
        return;
    }
    if (voice->cancel_on_accept || voice->info.muted) {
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

void nova_voice_message(nova_voice *voice, int type, const uint8_t *data, size_t len)
{
    if (!voice || voice->info.state == NOVA_VOICE_OFFLINE || !data) {
        return;
    }
    if (type == 2) {
        handle_speak_frame(voice, data, len);
        return;
    }
    if (type != 1 || nova_parse((const char *)data, len, &voice->parsed)) {
        return;
    }
    const nova_msg_t *parsed = &voice->parsed;
    switch (parsed->kind) {
    case NOVA_MSG_SPEAK_START: handle_speak_start(voice, parsed); break;
    case NOVA_MSG_SPEAK_END: handle_speak_end(voice, parsed); break;
    case NOVA_MSG_ERROR: handle_error(voice, parsed); break;
    case NOVA_MSG_LISTEN_REJECT: handle_listen_reject(voice, parsed); break;
    case NOVA_MSG_LISTEN_ACCEPT: handle_listen_accept(voice, parsed); break;
    case NOVA_MSG_LISTEN_END: handle_listen_end(voice, parsed); break;
    case NOVA_MSG_TRANSCRIPT: handle_transcript(voice, parsed); break;
    case NOVA_MSG_TEXT_REPLY: handle_text_reply(voice, parsed); break;
    case NOVA_MSG_TURN_EVENT: handle_turn_event(voice, parsed); break;
    default: break;
    }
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
        voice->turn_open = 1;
        set_state(voice, NOVA_VOICE_THINKING, voice->info.reason);
        voice->thinking_started = voice->config.ticks_ms(voice->config.ctx);
        voice->thinking_limit = 60000;
        voice->empty_transcript = 0;
        return;
    }
    int result = send_control(voice, SEND_CANCEL, voice->stream_id);
    set_state(voice, NOVA_VOICE_IDLE, result ? NOVA_VOICE_REASON_CORE_ERROR :
        voice->follow_turn ? NOVA_VOICE_REASON_NONE : NOVA_VOICE_REASON_NOTHING_HEARD);
}

void nova_voice_played(nova_voice *voice, uint32_t stream, int finished)
{
    if (!voice || voice->info.state != NOVA_VOICE_SPEAKING ||
        (stream != voice->speak_id && (!voice->drain_id || stream != voice->drain_id))) {
        return;
    }
    if (!finished) {
        voice->config.play_stop(voice->config.ctx);
        if (!voice->speak_received_end) {
            voice->pending_speak_cancel = voice->speak_id;
        }
        voice->drain_id = 0;
        voice->turn_open = 0;
        voice->notice_final_wait = 0;
        voice->pending_turn_error = 0;
        set_state(voice, NOVA_VOICE_IDLE, NOVA_VOICE_REASON_PLAYBACK);
        return;
    }
    if (stream == voice->drain_id) {
        voice->drain_id = 0;
        voice->pending_speak_done = stream;
        if (voice->speak_received_end && voice->speak_drained) {
            speech_drained(voice);
        }
        return;
    }
    if (stream != voice->speak_id || !voice->speak_ended) {
        return;
    }
    voice->speak_drained = 1;
    if (voice->speak_received_end) {
        voice->pending_speak_done = stream;
        if (!voice->drain_id) {
            speech_drained(voice);
        }
    }
}

static int flush_slot(nova_voice *voice, send_kind kind, uint32_t *slot)
{
    if (!*slot) {
        return 0;
    }
    int result = send_control(voice, kind, *slot);
    if (result == -1) {
        return -1;
    }
    *slot = 0;
    if (result) {
        voice->restart = 0;
        voice->turn_open = 0;
        voice->notice_final_wait = 0;
        voice->pending_turn_error = 0;
        if (voice->recording) {
            voice->recording = 0;
            stop_mic(voice);
        }
        if (voice->info.state == NOVA_VOICE_SPEAKING) {
            voice->config.play_stop(voice->config.ctx);
            voice->drain_id = 0;
        }
        set_state(voice, NOVA_VOICE_IDLE, NOVA_VOICE_REASON_CORE_ERROR);
        return -1;
    }
    return 0;
}

static void tick_speech(nova_voice *voice)
{
    if (voice->info.state == NOVA_VOICE_SPEAKING) {
        uint64_t now = voice->config.ticks_ms(voice->config.ctx);
        int drain_timeout = (voice->speak_ended && !voice->speak_drained &&
            now - voice->speak_drain_ms >= 60000) ||
            (voice->drain_id && now - voice->prior_drain_ms >= 60000);
        int stream_timeout = !voice->speak_received_end &&
            now - voice->speak_progress_ms >= 60000;
        if (drain_timeout || stream_timeout) {
            voice->config.play_stop(voice->config.ctx);
            if (!voice->speak_received_end) {
                voice->pending_speak_cancel = voice->speak_id;
            }
            voice->drain_id = 0;
            voice->turn_open = 0;
            voice->notice_final_wait = 0;
            voice->pending_turn_error = 0;
            set_state(voice, NOVA_VOICE_IDLE, drain_timeout ? NOVA_VOICE_REASON_PLAYBACK :
                NOVA_VOICE_REASON_TIMEOUT);
        }
    }
}

void nova_voice_tick(nova_voice *voice)
{
    if (!voice) {
        return;
    }
    tick_speech(voice);
    if (voice->follow_enabled && voice->info.state == NOVA_VOICE_THINKING &&
        voice->turn_finished && !voice->turn_open && voice->speak_drained &&
        voice->speak_received_end && voice->speak_turn_id && voice->has_turn_id &&
        voice->speak_turn_id == voice->turn_id && voice->speak_has_audio) {
        speech_drained(voice);
    }
    if (voice->pending_start) {
        voice->pending_start = 0;
        if (send_control(voice, SEND_START, 0)) {
            set_state(voice, NOVA_VOICE_IDLE, NOVA_VOICE_REASON_CORE_ERROR);
        } else {
            voice->accept_started = voice->config.ticks_ms(voice->config.ctx);
        }
    }
    if (!voice->recording &&
        (voice->info.state == NOVA_VOICE_LISTENING || voice->cancel_on_accept) &&
        voice->config.ticks_ms(voice->config.ctx) - voice->accept_started >= 10000) {
        int cancelled = voice->cancel_on_accept;
        voice->cancel_on_accept = 0;
        if (!cancelled) {
            set_state(voice, NOVA_VOICE_IDLE, NOVA_VOICE_REASON_TIMEOUT);
        }
    }
    if (voice->recording && voice->config.ticks_ms(voice->config.ctx) -
        voice->recording_started >= voice->recording_limit) {
        voice->info.recording_limit_reached = 1;
        nova_voice_end(voice, 1);
    }
    if (voice->info.state == NOVA_VOICE_THINKING &&
        voice->config.ticks_ms(voice->config.ctx) - voice->thinking_started >=
        voice->thinking_limit) {
        nova_voice_reason reason = voice->empty_transcript ? (voice->follow_turn ?
            NOVA_VOICE_REASON_NONE : NOVA_VOICE_REASON_NOTHING_HEARD) :
            voice->turn_finished ? NOVA_VOICE_REASON_NONE : NOVA_VOICE_REASON_TIMEOUT;
        voice->turn_open = 0;
        set_state(voice, NOVA_VOICE_IDLE, reason);
    }
    if (voice->restart && !voice->cancel_on_accept &&
        voice->info.state == NOVA_VOICE_SPEAKING) {
        interrupt_for_listen(voice);
    }
    if (flush_slot(voice, SEND_VOICE_SET, &voice->voice_set_pending) ||
        flush_slot(voice, SEND_CANCEL, &voice->pending_cancel) ||
        flush_slot(voice, SEND_SPEAK_CANCEL, &voice->pending_speak_cancel) ||
        flush_slot(voice, SEND_SPEAK_DONE, &voice->pending_speak_done)) {
        return;
    }
    if (voice->follow_wait && voice->follow_enabled && !voice->info.muted &&
        voice->info.state == NOVA_VOICE_IDLE && voice->info.reason == NOVA_VOICE_REASON_NONE &&
        voice->config.ticks_ms(voice->config.ctx) - voice->follow_started >= 300) {
        voice->follow_wait = 0;
        begin_listen(voice, 1);
    }
    if (voice->restart && !voice->cancel_on_accept &&
        !voice->pending_cancel && !voice->pending_speak_cancel) {
        voice->restart = 0;
        nova_voice_press(voice);
    }
}

int nova_voice_follow_waiting(const nova_voice *voice)
{
    return voice && voice->follow_wait;
}

int nova_voice_wake_turn(const nova_voice *voice)
{
    return voice && voice->wake_turn;
}

const nova_voice_info *nova_voice_status(const nova_voice *voice)
{
    return voice ? &voice->info : NULL;
}
