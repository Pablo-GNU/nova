#ifndef BOARD_NOVA_NET_H
#define BOARD_NOVA_NET_H

#include "nova/link.h"

void nova_net_fill(nova_link_config *config);
void nova_net_set_bound(int bound);
void nova_net_connected(void);

#endif
