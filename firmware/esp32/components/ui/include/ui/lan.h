#ifndef UI_LAN_H
#define UI_LAN_H
#include <stdint.h>
int lan_ipv4(const uint8_t address[4]);
int lan_ipv6(const uint8_t address[16]);
#endif
