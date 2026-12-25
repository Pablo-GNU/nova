#include "ui/voice_play.h"
#include <string.h>

int voice_play_init(voice_play *q, int16_t *storage, size_t capacity,
                    const voice_play_driver *driver)
{
    if (!q || !storage || !capacity || !driver || !driver->begin || !driver->write ||
        !driver->end || !driver->done || !driver->cancel || !driver->finished) {
        return 0;
    }
    memset(q, 0, sizeof(*q));
    q->storage = storage;
    q->capacity = capacity;
    q->driver = *driver;
    return 1;
}

void voice_play_start(voice_play *q, uint32_t stream)
{
    voice_play_end(q);
    q->open = 1;
    if (q->has_rejected || q->count == 4) {
        q->has_rejected = 1;
        q->rejected = stream;
        return;
    }
    voice_play_stream entry = {0};
    entry.id = stream;
    q->streams[q->count++] = entry;
}

void voice_play_write(voice_play *q, const int16_t *samples, size_t count)
{
    if (!q->open || q->has_rejected || !q->count) {
        return;
    }
    voice_play_stream *s = &q->streams[q->count - 1];
    if (s->failed || !count) {
        return;
    }
    if (!samples || count > q->capacity - q->used) {
        q->used -= s->count;
        s->count = 0;
        s->failed = 1;
        return;
    }
    size_t tail = (q->read + q->used) % q->capacity;
    for (size_t i = 0; i < count; i++) {
        q->storage[tail] = samples[i];
        tail = (tail + 1) % q->capacity;
    }
    q->used += count;
    s->count += count;
}

void voice_play_end(voice_play *q)
{
    if (!q->open) {
        return;
    }
    q->open = 0;
    if (!q->has_rejected && q->count) {
        q->streams[q->count - 1].ended = 1;
    }
}

static void request_cancel(voice_play *q)
{
    q->cancelling = 1;
    q->retry_cancel = q->driver.cancel(q->driver.ctx) != 0;
    q->active = 0;
    q->ending = 0;
}

void voice_play_stop(voice_play *q)
{
    if (q->active) {
        request_cancel(q);
    }
    q->count = 0;
    q->used = 0;
    q->open = 0;
    q->has_rejected = 0;
}

static void report_head(voice_play *q, int ok)
{
    uint32_t id = q->streams[0].id;
    q->used -= q->streams[0].count;
    q->read = (q->read + q->streams[0].count) % q->capacity;
    q->count--;
    memmove(q->streams, q->streams + 1, q->count * sizeof(q->streams[0]));
    q->driver.finished(q->driver.ctx, id, ok);
}

void voice_play_pump(voice_play *q)
{
    if (q->cancelling) {
        if (q->driver.done(q->driver.ctx) == VOICE_PLAY_PENDING) {
            if (q->retry_cancel) {
                q->retry_cancel = q->driver.cancel(q->driver.ctx) != 0;
            }
            return;
        }
        q->cancelling = 0;
        q->retry_cancel = 0;
    }
    if (!q->count) {
        if (q->has_rejected) {
            uint32_t id = q->rejected;
            q->has_rejected = 0;
            q->open = 0;
            q->driver.finished(q->driver.ctx, id, 0);
        }
        return;
    }
    voice_play_stream *s = &q->streams[0];
    if (s->failed) {
        if (q->active) {
            request_cancel(q);
        }
        report_head(q, 0);
        return;
    }
    if (q->active) {
        voice_play_result result = q->driver.done(q->driver.ctx);
        if (result != VOICE_PLAY_PENDING) {
            q->active = 0;
            int ok = result == VOICE_PLAY_FINISHED && q->ending;
            q->ending = 0;
            report_head(q, ok);
            return;
        }
    } else {
        if (!s->count && !s->ended) {
            return;
        }
        if (!s->count) {
            report_head(q, 1);
            return;
        }
        if (q->driver.begin(q->driver.ctx)) {
            if (q->driver.done(q->driver.ctx) == VOICE_PLAY_PENDING) {
                request_cancel(q);
            }
            report_head(q, 0);
            return;
        }
        q->active = 1;
    }
    if (s->count) {
        size_t available = q->capacity - q->read;
        if (available > s->count) {
            available = s->count;
        }
        size_t written = q->driver.write(q->driver.ctx, q->storage + q->read, available);
        if (written > available) {
            written = available;
        }
        q->read = (q->read + written) % q->capacity;
        q->used -= written;
        s->count -= written;
    }
    if (s->ended && !s->count && !q->ending) {
        q->driver.end(q->driver.ctx);
        q->ending = 1;
    }
}
