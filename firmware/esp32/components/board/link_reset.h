#ifndef BOARD_LINK_RESET_H
#define BOARD_LINK_RESET_H

int link_reset_start(unsigned targets);
int link_reset_poll(unsigned *succeeded);
int link_reset_nova_gone(void);

#endif
