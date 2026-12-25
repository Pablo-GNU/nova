#ifndef BOARD_NOVA_NET_H
#define BOARD_NOVA_NET_H

#include "nova/link.h"
#include "nova/renewer.h"

void nova_net_fill(nova_link_config *config);
void nova_net_set_bound(int bound);
void nova_net_connected(void);
void nova_net_reset_renewer(void);
nova_renewer *nova_net_renewer(void);

#endif
