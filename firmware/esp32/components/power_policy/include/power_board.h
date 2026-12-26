#pragma once

#include "power_policy.h"

typedef power_policy_input power_inputs_t;

void power_board_init(void);
void power_board_raise(void);
void power_board_ui(bool screen_active, bool setup_open);
void power_board_tick(const power_inputs_t *inputs);
