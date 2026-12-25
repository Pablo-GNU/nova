#include "ui/voice_play.h"
#include <assert.h>
#include <stdio.h>
#include <string.h>

typedef struct {
    voice_play_result result;
    int begins;
    int ends;
    int cancels;
    int begin_error;
    int cancel_error;
    size_t limit;
    int16_t samples[256];
    size_t samples_count;
    uint32_t ids[32];
    int oks[32];
    size_t reports;
    voice_play *reenter;
    int action;
} fake;

static int begin(void *ctx)
{
    fake *f = ctx;
    f->begins++;
    if (f->begin_error) {
        return -1;
    }
    f->result = VOICE_PLAY_PENDING;
    return 0;
}

static size_t write_samples(void *ctx, const int16_t *samples, size_t count)
{
    fake *f = ctx;
    if (count > f->limit) {
        count = f->limit;
    }
    assert(f->samples_count + count <= 256);
    memcpy(f->samples + f->samples_count, samples, count * sizeof(*samples));
    f->samples_count += count;
    return count;
}

static void end(void *ctx)
{
    fake *f = ctx;
    f->ends++;
}

static voice_play_result done(void *ctx)
{
    fake *f = ctx;
    return f->result;
}

static int cancel(void *ctx)
{
    fake *f = ctx;
    f->cancels++;
    return f->cancel_error;
}

static void finished(void *ctx, uint32_t id, int ok)
{
    fake *f = ctx;
    assert(f->reports < 32);
    f->ids[f->reports] = id;
    f->oks[f->reports++] = ok;
    if (f->action == 1) {
        f->action = 0;
        voice_play_start(f->reenter, 99);
        int16_t sample = 42;
        voice_play_write(f->reenter, &sample, 1);
        voice_play_end(f->reenter);
    } else if (f->action == 2) {
        f->action = 0;
        voice_play_stop(f->reenter);
    }
}

static void setup(voice_play *q, fake *f, int16_t *storage, size_t capacity)
{
    memset(f, 0, sizeof(*f));
    f->result = VOICE_PLAY_FINISHED;
    f->limit = 2;
    voice_play_driver driver = {begin, write_samples, end, done, cancel, finished, f};
    assert(voice_play_init(q, storage, capacity, &driver));
}

static void test_order(void)
{
    voice_play q;
    fake f;
    int16_t storage[5];
    int16_t a[] = {1, 2, 3, 4};
    int16_t b[] = {5, 6, 7};
    setup(&q, &f, storage, 5);
    voice_play_start(&q, 11);
    voice_play_write(&q, a, 4);
    voice_play_end(&q);
    voice_play_pump(&q);
    voice_play_start(&q, 12);
    voice_play_write(&q, b, 3);
    voice_play_end(&q);
    voice_play_pump(&q);
    assert(f.ends == 1);
    f.result = VOICE_PLAY_FINISHED;
    voice_play_pump(&q);
    voice_play_pump(&q);
    voice_play_pump(&q);
    f.result = VOICE_PLAY_FINISHED;
    voice_play_pump(&q);
    assert(f.reports == 2 && f.ids[0] == 11 && f.ids[1] == 12);
    assert(f.oks[0] && f.oks[1]);
    assert(f.samples_count == 7);
    for (size_t i = 0; i < 7; i++) {
        assert(f.samples[i] == (int16_t)(i + 1));
    }
}

static void test_overflow(void)
{
    voice_play q;
    fake f;
    int16_t storage[2];
    setup(&q, &f, storage, 2);
    for (uint32_t i = 1; i <= 6; i++) {
        voice_play_start(&q, i);
        voice_play_end(&q);
    }
    for (int i = 0; i < 8; i++) {
        voice_play_pump(&q);
    }
    assert(f.reports == 5 && f.begins == 0);
    for (size_t i = 0; i < 4; i++) {
        assert(f.ids[i] == i + 1 && f.oks[i]);
    }
    assert(f.ids[4] == 6 && !f.oks[4]);
}

static void test_cancel_and_failure(void)
{
    voice_play q;
    fake f;
    int16_t storage[2];
    int16_t samples[] = {7, 8, 9};
    setup(&q, &f, storage, 2);
    voice_play_start(&q, 1);
    voice_play_write(&q, samples, 2);
    voice_play_pump(&q);
    f.cancel_error = 1;
    voice_play_stop(&q);
    assert(f.cancels == 1 && f.reports == 0);
    voice_play_start(&q, 2);
    voice_play_write(&q, samples, 1);
    voice_play_end(&q);
    voice_play_pump(&q);
    assert(f.cancels == 2 && f.begins == 1);
    f.result = VOICE_PLAY_CANCELLED;
    voice_play_pump(&q);
    assert(f.begins == 2);
    voice_play_pump(&q);
    f.result = VOICE_PLAY_FINISHED;
    voice_play_pump(&q);
    assert(f.reports == 1 && f.ids[0] == 2 && f.oks[0]);
    voice_play_start(&q, 3);
    voice_play_write(&q, samples, 3);
    voice_play_end(&q);
    voice_play_pump(&q);
    assert(f.reports == 2 && f.ids[1] == 3 && !f.oks[1]);
    f.begin_error = 1;
    voice_play_start(&q, 4);
    voice_play_write(&q, samples, 1);
    voice_play_end(&q);
    voice_play_pump(&q);
    assert(f.reports == 3 && f.ids[2] == 4 && !f.oks[2]);
}

static void test_cancel_outcomes(void)
{
    voice_play q;
    fake f;
    int16_t storage[4];
    int16_t sample = 4;
    setup(&q, &f, storage, 4);
    voice_play_start(&q, 1);
    voice_play_write(&q, &sample, 1);
    voice_play_pump(&q);
    voice_play_stop(&q);
    assert(f.cancels == 1);
    voice_play_start(&q, 2);
    voice_play_write(&q, &sample, 1);
    voice_play_end(&q);
    voice_play_pump(&q);
    voice_play_pump(&q);
    assert(f.cancels == 1 && f.begins == 1 && f.reports == 0);
    f.result = VOICE_PLAY_CANCELLED;
    voice_play_pump(&q);
    assert(f.begins == 2);
    f.cancel_error = 1;
    voice_play_stop(&q);
    assert(f.cancels == 2);
    f.result = VOICE_PLAY_CANCELLED;
    voice_play_start(&q, 3);
    voice_play_write(&q, &sample, 1);
    voice_play_end(&q);
    voice_play_pump(&q);
    assert(f.cancels == 2 && f.begins == 3 && f.reports == 0);
    f.result = VOICE_PLAY_FINISHED;
    voice_play_pump(&q);
    assert(f.reports == 1 && f.ids[0] == 3 && f.oks[0]);
}

static void test_reentry_and_errors(void)
{
    voice_play q;
    fake f;
    int16_t storage[2];
    int16_t samples[] = {1, 2, 3};
    setup(&q, &f, storage, 2);
    f.reenter = &q;
    f.action = 1;
    voice_play_start(&q, 1);
    voice_play_end(&q);
    voice_play_pump(&q);
    assert(f.reports == 1 && f.ids[0] == 1);
    voice_play_pump(&q);
    assert(f.samples_count == 1 && f.samples[0] == 42);
    f.result = VOICE_PLAY_FINISHED;
    voice_play_pump(&q);
    assert(f.reports == 2 && f.ids[1] == 99 && f.oks[1]);
    voice_play_start(&q, 2);
    voice_play_write(&q, samples, 1);
    voice_play_pump(&q);
    voice_play_write(&q, samples, 3);
    voice_play_pump(&q);
    assert(f.reports == 3 && f.ids[2] == 2 && !f.oks[2] && f.cancels == 1);
    voice_play_start(&q, 3);
    voice_play_end(&q);
    voice_play_pump(&q);
    assert(f.reports == 3);
    f.result = VOICE_PLAY_CANCELLED;
    f.action = 2;
    voice_play_pump(&q);
    assert(f.reports == 4 && f.ids[3] == 3 && f.oks[3]);
    voice_play_start(&q, 4);
    voice_play_write(&q, samples, 1);
    voice_play_end(&q);
    f.begin_error = 1;
    f.result = VOICE_PLAY_PENDING;
    voice_play_pump(&q);
    assert(f.reports == 5 && f.ids[4] == 4 && !f.oks[4] && f.cancels == 2);
    voice_play_start(&q, 5);
    voice_play_end(&q);
    voice_play_pump(&q);
    assert(f.reports == 5);
    f.result = VOICE_PLAY_FAILED;
    voice_play_pump(&q);
    assert(f.reports == 6 && f.ids[5] == 5 && f.oks[5]);
}

typedef struct {
    uint32_t id;
    size_t total;
    size_t buffered;
    size_t delivered;
    int ended;
    int failed;
    int began;
    int begin_failed;
    int driver_ended;
    voice_play_result terminal;
} model_stream;

typedef struct {
    model_stream streams[4];
    size_t count;
    size_t used;
    uint32_t open_id;
    uint32_t rejected;
    int open;
    int has_rejected;
    uint32_t rng;
    voice_play_result result;
    int driver_ended;
    int cancel_delay;
    int cancel_requested;
    int finish_delay;
    int draining;
    unsigned completed;
    unsigned overflows;
    unsigned rejected_count;
    unsigned begin_failures;
    unsigned own_failures;
    unsigned cancel_errors;
    unsigned stopped_playing;
} model;

static uint32_t random_value(model *m)
{
    m->rng ^= m->rng << 13;
    m->rng ^= m->rng >> 17;
    m->rng ^= m->rng << 5;
    return m->rng;
}

static int16_t sample_value(uint32_t id, size_t position)
{
    return (int16_t)(((id % 64u) << 9) | (position % 512u));
}

static model_stream *open_stream(model *m)
{
    if (!m->open || m->has_rejected) {
        return NULL;
    }
    for (size_t i = 0; i < m->count; i++) {
        if (m->streams[i].id == m->open_id) {
            return &m->streams[i];
        }
    }
    return NULL;
}

static int model_begin(void *ctx)
{
    model *m = ctx;
    assert(m->count && m->result != VOICE_PLAY_PENDING);
    model_stream *s = &m->streams[0];
    assert(!s->began && !s->begin_failed);
    m->driver_ended = 0;
    m->cancel_delay = 0;
    m->cancel_requested = 0;
    if (!m->draining && random_value(m) % 12 == 0) {
        s->begin_failed = 1;
        m->begin_failures++;
        if (random_value(m) % 2) {
            m->result = VOICE_PLAY_PENDING;
        }
        return -1;
    }
    s->began = 1;
    m->result = VOICE_PLAY_PENDING;
    return 0;
}

static size_t model_write(void *ctx, const int16_t *samples, size_t count)
{
    model *m = ctx;
    assert(m->count && m->result == VOICE_PLAY_PENDING && !m->driver_ended);
    model_stream *s = &m->streams[0];
    assert(s->began && !s->failed);
    size_t take = m->draining ? count : random_value(m) % 9;
    if (take > count) {
        take = count;
    }
    assert(take <= s->buffered && take <= m->used);
    for (size_t i = 0; i < take; i++) {
        assert(samples[i] == sample_value(s->id, s->delivered + i));
    }
    s->delivered += take;
    s->buffered -= take;
    m->used -= take;
    return take;
}

static void model_end(void *ctx)
{
    model *m = ctx;
    assert(m->count && m->result == VOICE_PLAY_PENDING && !m->driver_ended);
    model_stream *s = &m->streams[0];
    assert(s->ended && !s->buffered && s->began);
    s->driver_ended = 1;
    m->driver_ended = 1;
    m->finish_delay = m->draining ? 0 : (int)(random_value(m) % 4);
}

static voice_play_result model_done(void *ctx)
{
    model *m = ctx;
    if (m->result != VOICE_PLAY_PENDING) {
        return m->result;
    }
    if (m->cancel_delay) {
        if (--m->cancel_delay == 0) {
            m->result = VOICE_PLAY_CANCELLED;
        }
    } else if (!m->draining && !m->cancel_requested && random_value(m) % 90 == 0) {
        m->result = random_value(m) % 2 ? VOICE_PLAY_FAILED : VOICE_PLAY_CANCELLED;
        m->own_failures++;
    } else if (m->driver_ended) {
        if (m->finish_delay) {
            m->finish_delay--;
        } else {
            m->result = VOICE_PLAY_FINISHED;
        }
    }
    if (m->result != VOICE_PLAY_PENDING && m->count && m->streams[0].began) {
        m->streams[0].terminal = m->result;
    }
    return m->result;
}

static int model_cancel(void *ctx)
{
    model *m = ctx;
    assert(m->result == VOICE_PLAY_PENDING);
    m->cancel_requested = 1;
    unsigned mode = m->draining ? 0 : random_value(m) % 5;
    if (mode >= 2) {
        m->cancel_errors++;
    }
    if (mode == 0 || mode == 2) {
        m->result = VOICE_PLAY_CANCELLED;
        m->cancel_delay = 0;
    } else if (mode == 1 || mode == 3) {
        m->cancel_delay = 1 + (int)(random_value(m) % 3);
    }
    return mode >= 2 ? -1 : 0;
}

static void model_finished(void *ctx, uint32_t id, int ok)
{
    model *m = ctx;
    if (m->count) {
        model_stream *s = &m->streams[0];
        assert(id == s->id);
        int expected = !s->failed && !s->begin_failed && s->ended && !s->buffered &&
            ((!s->began && !s->total) ||
             (s->driver_ended && s->terminal == VOICE_PLAY_FINISHED &&
              s->delivered == s->total));
        assert(ok == expected);
        if (!ok) {
            assert(s->failed || s->begin_failed ||
                   (s->began && (s->terminal == VOICE_PLAY_FAILED ||
                                 s->terminal == VOICE_PLAY_CANCELLED)));
        }
        if (ok && s->total) {
            m->completed++;
        }
        assert(m->used >= s->buffered);
        m->used -= s->buffered;
        m->count--;
        memmove(m->streams, m->streams + 1, m->count * sizeof(m->streams[0]));
    } else {
        assert(m->has_rejected && id == m->rejected && !ok);
        m->has_rejected = 0;
        m->open = 0;
    }
}

static void model_close(model *m)
{
    model_stream *s = open_stream(m);
    if (s) {
        s->ended = 1;
    }
    m->open = 0;
}

static void test_random_model(void)
{
    voice_play q;
    int16_t storage[37];
    model m = {0};
    m.rng = 1234567;
    m.result = VOICE_PLAY_FINISHED;
    voice_play_driver driver = {
        model_begin, model_write, model_end, model_done, model_cancel, model_finished, &m
    };
    assert(voice_play_init(&q, storage, 37, &driver));
    for (uint32_t i = 1; i <= 100000; i++) {
        unsigned op = random_value(&m) % 100;
        if (op < 13) {
            model_close(&m);
            m.open = 1;
            m.open_id = i;
            if (m.has_rejected || m.count == 4) {
                m.has_rejected = 1;
                m.rejected = i;
                m.rejected_count++;
            } else {
                model_stream s = {0};
                s.id = i;
                m.streams[m.count++] = s;
            }
            voice_play_start(&q, i);
        } else if (op < 39) {
            int16_t samples[20];
            size_t n = random_value(&m) % 21;
            model_stream *s = open_stream(&m);
            size_t position = s ? s->total : 0;
            for (size_t j = 0; j < n; j++) {
                samples[j] = sample_value(m.open_id, position + j);
            }
            if (s && !s->failed && n) {
                if (n > 37 - m.used) {
                    m.used -= s->buffered;
                    s->buffered = 0;
                    s->failed = 1;
                    m.overflows++;
                } else {
                    s->total += n;
                    s->buffered += n;
                    m.used += n;
                }
            }
            voice_play_write(&q, samples, n);
        } else if (op < 50) {
            model_close(&m);
            voice_play_end(&q);
        } else if (op < 52) {
            if (m.result == VOICE_PLAY_PENDING && m.count && m.streams[0].began) {
                m.stopped_playing++;
            }
            voice_play_stop(&q);
            m.count = 0;
            m.used = 0;
            m.open = 0;
            m.has_rejected = 0;
        } else {
            voice_play_pump(&q);
        }
    }
    model_close(&m);
    voice_play_end(&q);
    m.draining = 1;
    for (int i = 0; i < 1000 &&
         (m.count || m.has_rejected || m.result == VOICE_PLAY_PENDING); i++) {
        voice_play_pump(&q);
    }
    assert(!m.count && !m.has_rejected && !m.used && m.result != VOICE_PLAY_PENDING);
    for (int i = 0; i < 10; i++) {
        voice_play_pump(&q);
    }
    assert(m.completed > 10 && m.overflows > 10 && m.rejected_count > 10);
    assert(m.begin_failures > 10 && m.own_failures > 10 && m.cancel_errors > 10);
    assert(m.stopped_playing > 10);
    printf("model: completed=%u overflow=%u rejected=%u begin_fail=%u own_fail=%u "
           "cancel_error=%u stop_playing=%u\n", m.completed, m.overflows, m.rejected_count,
           m.begin_failures, m.own_failures, m.cancel_errors, m.stopped_playing);
}

static void test_start_closes_accepted(void)
{
    voice_play q;
    fake f;
    int16_t storage[8];
    int16_t sample = 9;
    setup(&q, &f, storage, 8);
    voice_play_start(&q, 1);
    voice_play_write(&q, &sample, 1);
    voice_play_start(&q, 2);
    voice_play_end(&q);
    voice_play_pump(&q);
    assert(f.ends == 1);
    f.result = VOICE_PLAY_FINISHED;
    voice_play_pump(&q);
    voice_play_pump(&q);
    assert(f.reports == 2 && f.ids[0] == 1 && f.ids[1] == 2);
}

static void test_start_closes_before_rejection(void)
{
    voice_play q;
    fake f;
    int16_t storage[8];
    setup(&q, &f, storage, 8);
    for (uint32_t i = 1; i <= 5; i++) {
        voice_play_start(&q, i);
    }
    voice_play_end(&q);
    for (int i = 0; i < 6; i++) {
        voice_play_pump(&q);
    }
    assert(f.reports == 5 && f.ids[3] == 4 && f.ids[4] == 5 && !f.oks[4]);
}

int main(int argc, char **argv)
{
    if (argc > 1 && !strcmp(argv[1], "model")) {
        test_random_model();
        return 0;
    }
    if (argc > 1 && !strcmp(argv[1], "accepted")) {
        test_start_closes_accepted();
        return 0;
    }
    if (argc > 1 && !strcmp(argv[1], "rejected")) {
        test_start_closes_before_rejection();
        return 0;
    }
    test_start_closes_accepted();
    test_start_closes_before_rejection();
    test_order();
    test_overflow();
    test_cancel_and_failure();
    test_cancel_outcomes();
    test_reentry_and_errors();
    test_random_model();
    puts("voice playback: PASS");
    return 0;
}
