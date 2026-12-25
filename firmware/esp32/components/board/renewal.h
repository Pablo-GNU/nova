#ifndef BOARD_RENEWAL_H
#define BOARD_RENEWAL_H

#include "nova/link.h"

void renewal_step(nova_link *link, nova_link_state state, nova_link_reason reason, int quiet);
int renewal_message(nova_ws_type type, const uint8_t *data, size_t length);

#endif
