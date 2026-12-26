#ifndef NOVA_WAKE_H
#define NOVA_WAKE_H

#include <stdbool.h>
#include <stddef.h>
#include <stdint.h>

/* Only «oye Nova». Since protocol 1.16 core confirms the phrase, false detections stay
 * silent and the detector can be more sensitive. With this model and 10 h of speech, 250
 * finds 53% of synthetic calls with 0.5 false detections/hour; 200 finds about 72% with 4.5.
 * On the user's recording, 250 and 200 find 15 and 18 of 20 calls, respectively. */
#define NOVA_WAKE_CUTOFF 200
#define NOVA_WAKE_CUTOFF_UNCHECKED 250
#define NOVA_WAKE_WINDOW 5

typedef struct {
    uint8_t values[NOVA_WAKE_WINDOW];
    unsigned sum;
    unsigned count;
    unsigned next;
    unsigned refractory;
    uint8_t cutoff;
} nova_wake_detector;

void nova_wake_detector_init(nova_wake_detector *detector, uint8_t cutoff);
void nova_wake_reset(nova_wake_detector *detector);
bool nova_wake_decide(nova_wake_detector *detector, uint8_t output);
bool nova_wake_accept(unsigned mean, bool checked);

typedef struct {
    bool idle;
    bool connected;
    bool muted;
    bool paused;
    bool playing;
    bool follow_up;
    uint32_t playback_ended_ms;
} nova_wake_facts;

typedef struct {
    bool open;
    bool ready;
    uint32_t opened_ms;
} nova_wake_gate_state;

/* Unsigned elapsed times assume updates at least once per clock wrap. */
bool nova_wake_gate(const nova_wake_facts *facts, uint32_t now_ms);
bool nova_wake_gate_is_open(const nova_wake_gate_state *state);
/* Returns true when outputs may be fed to the detector; zero-initialize state. */
bool nova_wake_gate_update(nova_wake_gate_state *state, nova_wake_detector *detector,
                           const nova_wake_facts *facts, uint32_t now_ms);

typedef struct {
    int16_t *buffer;
    size_t capacity;
    size_t head;
    size_t count;
    size_t lost;
    bool active;
} nova_wake_preroll;

void nova_wake_preroll_init(nova_wake_preroll *ring, int16_t *buffer, size_t capacity);
void nova_wake_preroll_start(nova_wake_preroll *ring);
void nova_wake_preroll_append(nova_wake_preroll *ring, const int16_t *samples, size_t count);
size_t nova_wake_preroll_read(nova_wake_preroll *ring, int16_t *out, size_t count);
void nova_wake_preroll_end(nova_wake_preroll *ring);

#endif
