#include "ui/lan.h"

int lan_ipv4(const uint8_t a[4])
{
    return a[0] == 10 || a[0] == 127 ||
           (a[0] == 172 && a[1] >= 16 && a[1] <= 31) ||
           (a[0] == 192 && a[1] == 168) || (a[0] == 169 && a[1] == 254);
}
