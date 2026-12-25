#include "nova_service_wants.h"

#include <assert.h>
#include <stdio.h>
#include <string.h>

int main(void)
{
    char data[600];
    memset(data, 'x', sizeof(data));
    assert(nova_service_wants(data, 0));
    assert(nova_service_wants(data, 512));
    assert(!nova_service_wants(data, 513));
    memcpy(data + 584, "control.quiet.", 14);
    assert(nova_service_wants(data, 598));
    assert(!nova_service_wants(data, 597));
    data[2] = '\0';
    assert(nova_service_wants(data, sizeof(data)));
    puts("service wants: PASS");
    return 0;
}
