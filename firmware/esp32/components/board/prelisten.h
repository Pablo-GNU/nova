#ifndef BOARD_PRELISTEN_H
#define BOARD_PRELISTEN_H
#include <stddef.h>
#include <stdint.h>

typedef struct {
    int16_t *samples;
    size_t capacity;
    size_t start;
    size_t count;
} prelisten_ring;

void prelisten_ring_init(prelisten_ring *ring, int16_t *storage, size_t capacity);
void prelisten_ring_write(prelisten_ring *ring, const int16_t *samples, size_t count);
size_t prelisten_ring_read(prelisten_ring *ring, int16_t *samples, size_t count);
void prelisten_ring_clear(prelisten_ring *ring);

typedef struct {
    uint64_t started_ms;
    int active;
} prelisten_state;

typedef enum {
    PRELISTEN_WAKE, PRELISTEN_ACCEPT, PRELISTEN_CANCEL, PRELISTEN_POLL
} prelisten_input;
typedef enum {
    PRELISTEN_KEEP, PRELISTEN_START, PRELISTEN_STOP, PRELISTEN_ADOPT, PRELISTEN_RESTART,
    PRELISTEN_END
} prelisten_action;

prelisten_action prelisten_event(prelisten_state *state, prelisten_input input,
                                 uint64_t now_ms, int healthy);
int prelisten_wake_ready(size_t samples);
int prelisten_copy_ok(size_t samples, uint32_t elapsed_us);
int prelisten_route_frame(size_t *left, size_t count);
prelisten_action prelisten_resolve_adoption(prelisten_action action, int wake);
#endif
