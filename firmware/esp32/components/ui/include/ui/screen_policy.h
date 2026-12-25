#ifndef UI_SCREEN_POLICY_H
#define UI_SCREEN_POLICY_H
#include <stdint.h>
#include "ui/pair_view.h"
typedef enum { SCREEN_WIFI, SCREEN_IDLE, SCREEN_PAIR } screen_choice;
typedef struct {
    int network;
    uint32_t generation;
    int has_event;
    pair_screen event;
    int paired_in_boot;
    int dismissed;
    uint64_t bound_at_ms;
} screen_policy;
void screen_policy_network(screen_policy *s, int up, uint32_t generation);
int screen_policy_event(screen_policy *s, pair_screen event, int paired_now,
                        uint32_t generation, uint64_t now);
void screen_policy_dismiss(screen_policy *s);
screen_choice screen_policy_choose(const screen_policy *s, int setup, uint64_t now);
pair_screen screen_policy_pair_screen(const screen_policy *s);
#endif
