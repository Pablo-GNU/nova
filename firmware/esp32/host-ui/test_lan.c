#include "ui/lan.h"
#include <assert.h>
#include <stdio.h>
int main(void)
{
    assert(lan_ipv4((uint8_t[]){10,1,2,3}));
    assert(lan_ipv4((uint8_t[]){172,16,0,1}));
    assert(lan_ipv4((uint8_t[]){172,31,255,255}));
    assert(!lan_ipv4((uint8_t[]){172,32,0,1}));
    assert(lan_ipv4((uint8_t[]){192,168,0,1}));
    assert(lan_ipv4((uint8_t[]){127,0,0,1}));
    assert(lan_ipv4((uint8_t[]){169,254,1,1}));
    assert(!lan_ipv4((uint8_t[]){100,64,1,1}));
    assert(!lan_ipv4((uint8_t[]){8,8,8,8}));
    puts("LAN peer policy: PASS");
    return 0;
}
