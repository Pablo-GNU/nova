#include "nova/renewal.h"

#include <assert.h>
#include <stdio.h>

int main(void)
{
    nova_renewal_timer timer;
    nova_renewal_timer_start(&timer, 100, 1000, 120);
    assert(!nova_renewal_timer_expired(&timer, 100, 1119));
    assert(nova_renewal_timer_expired(&timer, 100, 1120));
    nova_renewal_timer_start(&timer, 100, 1000, 120);
    assert(nova_renewal_timer_expired(&timer, 220, 1000));
    nova_renewal_timer_start(&timer, 100, 1000, 120);
    assert(!nova_renewal_timer_expired(&timer, 0, 1001));
    assert(!nova_renewal_timer_expired(&timer, 0, 1119));
    assert(nova_renewal_timer_expired(&timer, 0, 1120));
    assert(!nova_renewal_due(11, 0, 0, 0));
    assert(!nova_renewal_due(12, 0, 1728001, 0));
    assert(nova_renewal_due(12, 0, 1728000, 0));
    assert(!nova_renewal_due(12, 0, 1771201, 43200));
    assert(nova_renewal_due(12, 0, 1771200, 43200));
    assert(nova_renewal_retry_delay(1, 0, 1) == 3600);
    assert(nova_renewal_retry_delay(1, 600, 1) == 4200);
    assert(nova_renewal_retry_delay(1, 0, 0) == 4200);
    assert(nova_renewal_retry_delay(0, 0, 1) == 86400);
    puts("renewal timing tests passed");
    return 0;
}
