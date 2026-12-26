#include "nova_wake.h"
#include "wake_decide_fixture.h"
#include <assert.h>
#include <stdint.h>
#include <stdio.h>

static void test_decide(void)
{
    nova_wake_detector d;
    assert(NOVA_WAKE_CUTOFF == 200);
    nova_wake_detector_init(&d, 100);
    for (int i = 0; i < 4; i++) {
        assert(!nova_wake_decide(&d, 100));
    }
    assert(!nova_wake_decide(&d, 100));
    assert(nova_wake_decide(&d, 105));
    for (int i = 0; i < 24; i++) {
        assert(!nova_wake_decide(&d, 255));
    }
    assert(nova_wake_decide(&d, 255));
    nova_wake_reset(&d);
    for (int i = 0; i < 4; i++) {
        assert(!nova_wake_decide(&d, 255));
    }
    assert(nova_wake_decide(&d, 255));
    nova_wake_detector_init(&d, NOVA_WAKE_CUTOFF_UNCHECKED);
    for (int i = 0; i < 5; i++) {
        assert(!nova_wake_decide(&d, 250));
    }
    assert(nova_wake_decide(&d, 251));
    nova_wake_detector_init(&d, FIXTURE_CUTOFF);
    for (size_t i = 0; i < sizeof(fixture_outputs); i++) {
        assert(nova_wake_decide(&d, fixture_outputs[i]) == !!fixture_detections[i]);
    }
}

static void test_accept(void)
{
    const unsigned means[] = {199, 200, 249, 250};
    const bool checked[] = {false, true, true, true};
    const bool unchecked[] = {false, false, false, true};
    for (size_t i = 0; i < sizeof(means) / sizeof(means[0]); i++) {
        assert(nova_wake_accept(means[i], true) == checked[i]);
        assert(nova_wake_accept(means[i], false) == unchecked[i]);
    }
}

static void test_gate(void)
{
    nova_wake_facts f = { .idle = true, .connected = true, .playback_ended_ms = 100 };
    nova_wake_detector d;
    nova_wake_gate_state state = {0};
    nova_wake_detector_init(&d, 0);
    assert(!nova_wake_gate(&f, 399));
    assert(nova_wake_gate(&f, 400));
    f.idle = false;
    assert(!nova_wake_gate(&f, 400));
    f.idle = true;
    f.connected = false;
    assert(!nova_wake_gate(&f, 400));
    f.connected = true;
    f.muted = true;
    assert(!nova_wake_gate(&f, 400));
    f.muted = false;
    f.paused = true;
    assert(!nova_wake_gate(&f, 400));
    f.paused = false;
    f.playing = true;
    assert(!nova_wake_gate(&f, 400));
    f.playing = false;
    f.follow_up = true;
    assert(!nova_wake_gate(&f, 400));
    f.follow_up = false;
    for (int i = 0; i < 4; i++) {
        assert(!nova_wake_decide(&d, 255));
    }
    assert(!nova_wake_gate_is_open(&state));
    assert(!nova_wake_gate_update(&state, &d, &f, 400));
    assert(nova_wake_gate_is_open(&state));
    assert(!nova_wake_gate_update(&state, &d, &f, 1399));
    assert(nova_wake_gate_update(&state, &d, &f, 1400));
    assert(nova_wake_gate_is_open(&state));
    assert(!nova_wake_decide(&d, 255));
    f.muted = true;
    assert(!nova_wake_gate_update(&state, &d, &f, 1401));
    assert(!nova_wake_gate_is_open(&state));
    f.muted = false;
    assert(!nova_wake_gate_update(&state, &d, &f, 1402));
    assert(!nova_wake_decide(&d, 255));
    assert(nova_wake_gate_update(&state, &d, &f, 2402));
    f.playback_ended_ms = UINT32_MAX - 100;
    assert(!nova_wake_gate(&f, 198));
    assert(nova_wake_gate(&f, 199));
    f.playback_ended_ms = UINT32_MAX - 500;
    state.open = false;
    assert(!nova_wake_gate_update(&state, &d, &f, UINT32_MAX - 10));
    assert(!nova_wake_gate_update(&state, &d, &f, 988));
    assert(nova_wake_gate_update(&state, &d, &f, 989));
}

static void test_preroll(void)
{
    int16_t storage[4];
    int16_t out[8];
    const int16_t input[] = {1, 2, 3, 4, 5, 6};
    nova_wake_preroll p;
    nova_wake_preroll_init(&p, storage, 4);
    nova_wake_preroll_append(&p, input, 2);
    assert(nova_wake_preroll_read(&p, out, 8) == 0);
    nova_wake_preroll_start(&p);
    nova_wake_preroll_append(&p, input, 3);
    assert(nova_wake_preroll_read(&p, out, 2) == 2);
    assert(out[0] == 1 && out[1] == 2);
    nova_wake_preroll_append(&p, input + 3, 3);
    nova_wake_preroll_append(&p, input, 2);
    assert(p.lost == 2);
    assert(nova_wake_preroll_read(&p, out, 8) == 4);
    assert(out[0] == 3 && out[1] == 4 && out[2] == 5 && out[3] == 6);
    nova_wake_preroll_end(&p);
    nova_wake_preroll_init(&p, NULL, 0);
    nova_wake_preroll_start(&p);
    nova_wake_preroll_append(&p, input, 6);
    assert(p.lost == 6);
    assert(nova_wake_preroll_read(&p, out, 8) == 0);
    nova_wake_preroll_end(&p);
    assert(p.lost == 0);
}

int main(void)
{
    test_decide();
    test_accept();
    test_gate();
    test_preroll();
    puts("wake tests passed");
    return 0;
}
