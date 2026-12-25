#ifndef BOARD_PRELISTEN_H
#define BOARD_PRELISTEN_H
#include <stdint.h>

typedef struct {
    uint64_t started_ms;
    int active;
} prelisten_state;

typedef enum {
    PRELISTEN_WAKE, PRELISTEN_ACCEPT, PRELISTEN_CANCEL, PRELISTEN_POLL
} prelisten_input;
typedef enum {
    PRELISTEN_KEEP, PRELISTEN_START, PRELISTEN_STOP, PRELISTEN_ADOPT, PRELISTEN_RESTART
} prelisten_action;

prelisten_action prelisten_event(prelisten_state *state, prelisten_input input,
                                 uint64_t now_ms, int healthy);
#endif
