#include "ui/address_policy.h"
#include <assert.h>
#include <stdio.h>
int main(void)
{
    assert(address_classify("10.0.0.1:42") == ADDRESS_LAN);
    assert(address_classify("172.16.0.1:1") == ADDRESS_LAN);
    assert(address_classify("172.31.255.255:1") == ADDRESS_LAN);
    assert(address_classify("172.32.0.1:1") == ADDRESS_OTHER);
    assert(address_classify("192.168.1.1:1") == ADDRESS_LAN);
    assert(address_classify("100.64.0.1:1") == ADDRESS_TUNNEL);
    assert(address_classify("100.127.255.255:1") == ADDRESS_TUNNEL);
    assert(address_classify("100.128.0.1:1") == ADDRESS_OTHER);
    assert(address_classify("10.0.0.999:1") == ADDRESS_OTHER);
    assert(address_classify("home.example:1") == ADDRESS_OTHER);
    assert(address_classify("[::1]:1") == ADDRESS_OTHER);
    const char *a[] = {"100.64.1.1:1", "example:1", "10.1.1.1:1"};
    address_policy p = {0};
    address_policy_network(&p, 0);
    assert(address_policy_next(&p, a, 3) == 1);
    assert(address_policy_next(&p, a, 3) == 2);
    assert(address_policy_next(&p, a, 3) == 0);
    assert(address_policy_next(&p, a, 3) == 1);
    address_policy_connected(&p, ADDRESS_TUNNEL, 1000);
    assert(!address_policy_probe_due(&p, 60999));
    assert(address_policy_probe_due(&p, 61000));
    address_policy_probe(&p, 0, 61000);
    assert(!address_policy_probe_due(&p, 180999));
    assert(address_policy_probe_due(&p, 181000));
    address_policy_probe(&p, 1, 181000);
    assert(address_policy_next(&p, a, 3) == 2);
    address_policy_failed(&p, ADDRESS_LAN, 181001);
    assert(address_policy_next(&p, a, 3) == 0);
    address_policy_connected(&p, ADDRESS_TUNNEL, 181002);
    assert(!address_policy_probe_due(&p, 481001));
    assert(address_policy_probe_due(&p, 481002));
    address_policy_probe(&p, 0, 481002);
    assert(address_policy_probe_due(&p, 1081002));
    address_policy_connected(&p, ADDRESS_TUNNEL, 2000000);
    assert(!address_policy_probe_due(&p, 2599999));
    assert(address_policy_probe_due(&p, 2600000));
    address_policy_network(&p, 1081000);
    assert(!address_policy_probe_due(&p, 2000000));
    assert(address_policy_next(&p, a, 3) == 1);
    const char *pair[] = {"10.1.1.1:1", "100.64.1.1:1"};
    address_policy_network(&p, 0);
    assert(address_policy_next(&p, pair, 2) == 0);
    address_policy_connected(&p, ADDRESS_LAN, 1);
    assert(address_policy_next(&p, pair, 2) == 0);
    address_policy_connected(&p, ADDRESS_TUNNEL, 2);
    assert(address_policy_next(&p, pair, 2) == 0);
    const char *one[] = {"10.1.1.1:1"};
    address_policy_network(&p, 0);
    assert(address_policy_next(&p, one, 1) == 0);
    address_policy_connected(&p, ADDRESS_TUNNEL, 0);
    assert(!address_policy_probe_due(&p, 1000000));
    puts("address policy: PASS");
    return 0;
}
