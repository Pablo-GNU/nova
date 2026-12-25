#include "ui/lan.h"
#include <string.h>

int lan_ipv4(const uint8_t a[4])
{
    return a[0] == 10 || a[0] == 127 ||
           (a[0] == 172 && a[1] >= 16 && a[1] <= 31) ||
           (a[0] == 192 && a[1] == 168) || (a[0] == 169 && a[1] == 254);
}

int lan_ipv6(const uint8_t a[16])
{
    static const uint8_t loopback[16] = {0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 1};
    static const uint8_t mapped[12] = {0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0xff, 0xff};
    if (!memcmp(a, mapped, sizeof mapped)) return lan_ipv4(a + 12);
    return !memcmp(a, loopback, sizeof loopback) || (a[0] & 0xfe) == 0xfc ||
           (a[0] == 0xfe && (a[1] & 0xc0) == 0x80);
}
