#include <assert.h>
#include "prelisten.h"
#include "ui/audio_buf.h"

static void test_copy_budget(void)
{
    assert(prelisten_copy_ok(24000, 9999));
    assert(prelisten_copy_ok(24000, 10000) == 0);
    assert(prelisten_copy_ok(0, 10000) == 1);
}

static void test_handover(void)
{
    int16_t storage[8];
    int16_t produced[12];
    int16_t captured[12];
    int16_t capture_storage[16];
    audio_ring capture;
    prelisten_ring ring;
    for (int i = 0; i < 12; i++) {
        produced[i] = (int16_t)i;
    }
    prelisten_ring_init(&ring, storage, 8);
    prelisten_ring_write(&ring, produced, 10);
    assert(audio_ring_init(&capture, capture_storage, 16));
    size_t count = prelisten_ring_read(&ring, captured, 8);
    assert(count == 8);
    assert(audio_ring_write(&capture, captured, count) == count);
    assert(audio_ring_write(&capture, produced + 10, 2) == 2);
    count = audio_ring_read(&capture, captured, 12);
    assert(count == 10);
    for (size_t i = 0; i < count; i++) {
        assert(captured[i] == (int16_t)(i + 2));
    }
    assert(!prelisten_wake_ready(12799));
    assert(prelisten_wake_ready(12800));
    size_t left = 5;
    unsigned sent = 0;
    unsigned fed = 0;
    for (unsigned frame = 0; frame < 3; frame++) {
        sent++;
        if (prelisten_route_frame(&left, 4)) {
            fed++;
            assert(frame == 2);
        }
        if (frame == 0) {
            assert(left == 1);
        }
    }
    assert(left == 0 && sent == 3 && fed == 1);
    assert(prelisten_resolve_adoption(PRELISTEN_RESTART, 0) == PRELISTEN_RESTART);
    assert(prelisten_resolve_adoption(PRELISTEN_RESTART, 1) == PRELISTEN_END);
    assert(prelisten_resolve_adoption(PRELISTEN_ADOPT, 1) == PRELISTEN_ADOPT);
}

static void test_ring(void)
{
    int16_t storage[5];
    int16_t output[5];
    const int16_t first[] = {1, 2, 3};
    const int16_t next[] = {4, 5, 6, 7};
    prelisten_ring ring;
    prelisten_ring_init(&ring, storage, 5);
    prelisten_ring_write(&ring, first, 3);
    assert(prelisten_ring_read(&ring, output, 5) == 3);
    assert(output[0] == 1 && output[1] == 2 && output[2] == 3);
    prelisten_ring_write(&ring, first, 3);
    prelisten_ring_write(&ring, next, 4);
    assert(prelisten_ring_read(&ring, output, 5) == 5);
    for (int i = 0; i < 5; i++) {
        assert(output[i] == i + 3);
    }
    prelisten_ring_write(&ring, first, 3);
    prelisten_ring_clear(&ring);
    assert(prelisten_ring_read(&ring, output, 5) == 0);
}

int main(void)
{
    test_ring();
    test_handover();
    test_copy_budget();
    prelisten_state state = {0};
    assert(prelisten_event(&state, PRELISTEN_ACCEPT, 0, 1) == PRELISTEN_RESTART);
    assert(prelisten_event(&state, PRELISTEN_WAKE, 100, 1) == PRELISTEN_START);
    assert(prelisten_event(&state, PRELISTEN_POLL, 1999, 1) == PRELISTEN_KEEP);
    assert(prelisten_event(&state, PRELISTEN_ACCEPT, 1999, 1) == PRELISTEN_ADOPT);
    assert(prelisten_event(&state, PRELISTEN_WAKE, 2000, 1) == PRELISTEN_START);
    assert(prelisten_event(&state, PRELISTEN_ACCEPT, 3900, 1) == PRELISTEN_RESTART);
    assert(prelisten_event(&state, PRELISTEN_WAKE, 4000, 1) == PRELISTEN_START);
    assert(prelisten_event(&state, PRELISTEN_CANCEL, 4001, 1) == PRELISTEN_STOP);
    assert(prelisten_event(&state, PRELISTEN_WAKE, 5000, 1) == PRELISTEN_START);
    assert(prelisten_event(&state, PRELISTEN_CANCEL, 5001, 1) == PRELISTEN_STOP);
    assert(prelisten_event(&state, PRELISTEN_WAKE, 6000, 1) == PRELISTEN_START);
    assert(prelisten_event(&state, PRELISTEN_POLL, 6001, 0) == PRELISTEN_STOP);
    assert(prelisten_event(&state, PRELISTEN_ACCEPT, 6002, 1) == PRELISTEN_RESTART);
    assert(prelisten_event(&state, PRELISTEN_WAKE, 7000, 1) == PRELISTEN_START);
    assert(prelisten_event(&state, PRELISTEN_WAKE, 7001, 1) == PRELISTEN_KEEP);
    assert(prelisten_event(&state, PRELISTEN_ACCEPT, 7002, 0) == PRELISTEN_RESTART);
    assert(prelisten_event(&state, PRELISTEN_WAKE, 8000, 1) == PRELISTEN_START);
    assert(prelisten_event(&state, PRELISTEN_POLL, 9900, 1) == PRELISTEN_STOP);
    return 0;
}
