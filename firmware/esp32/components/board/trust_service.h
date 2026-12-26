#ifndef BOARD_TRUST_SERVICE_H
#define BOARD_TRUST_SERVICE_H

#include "nova/link.h"

int trust_message(nova_ws_type type, const uint8_t *data, size_t length);
int trust_pending(void);
void trust_step(nova_link *link, nova_link_state state, int quiet);

#endif
