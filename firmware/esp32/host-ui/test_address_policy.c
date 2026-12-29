#include "ui/address_policy.h"
#include <assert.h>
#include <stdio.h>
static void rotation_after_probe(const char *const *addresses, int reachable)
{
    address_policy p = {0};
    size_t dials[12];
    address_policy_network(&p, 0);
    (void)address_policy_next(&p, addresses, 3);
    address_policy_connected(&p, ADDRESS_TUNNEL, 1);
    assert(address_policy_probe_due(&p, 60001));
    address_policy_probe(&p, reachable ? 0 : -1, 60001);
    for (size_t i = 0; i < 12; ++i) {
        dials[i] = address_policy_next(&p, addresses, 3);
        assert(dials[i] < 3);
        address_policy_failed(&p, address_classify(addresses[dials[i]]), 60002 + i);
    }
    if (reachable) assert(dials[0] == 0 && dials[1] == 2);
    for (size_t start = 0; start + 6 <= 12; ++start) {
        unsigned seen = 0;
        for (size_t i = start; i < start + 6; ++i) seen |= 1u << dials[i];
        assert(seen == 7);
    }
}

static void probe_winner(void)
{
    const char *a[] = {"10.1.1.1:1", "10.2.2.2:1", "100.64.1.1:1"};
    address_policy p = {0};
    address_policy_network(&p, 0);
    (void)address_policy_next(&p, a, 3);
    address_policy_connected(&p, ADDRESS_TUNNEL, 1);
    address_policy_probe(&p, 1, 60001);
    assert(address_policy_next(&p, a, 3) == 1);
    address_policy_failed(&p, ADDRESS_LAN, 60002);
    assert(address_policy_next(&p, a, 3) == 2);
    for (size_t start = 0; start < 6; ++start) {
        unsigned seen = 0;
        for (size_t i = 0; i < 6; ++i) {
            size_t index = address_policy_next(&p, a, 3);
            seen |= 1u << index;
            address_policy_failed(&p, address_classify(a[index]), 60003 + i);
        }
        assert(seen == 7);
    }
    address_policy_network(&p, 0);
    address_policy_probe(&p, 3, 1);
    assert(address_policy_next(&p, a, 3) == 0);
    address_policy_probe(&p, 2, 1);
    assert(address_policy_next(&p, a, 3) == 1);
}

static void lan_before_other(void)
{
    const char *a[] = {"example:1", "10.2.2.2:1", "100.64.1.1:1"};
    address_policy p = {0};
    address_policy_network(&p, 0);
    assert(address_policy_next(&p, a, 3) == 1);
    assert(address_policy_next(&p, a, 3) == 0);
    assert(address_policy_next(&p, a, 3) == 2);
}

int main(int argc, char **argv)
{
    if (argc > 1) {
        if (argv[1][0] == 'p') probe_winner();
        else lan_before_other();
        return 0;
    }
    probe_winner();
    lan_before_other();
    size_t cursor = 0;
    assert(address_probe_next(&cursor, 3) == 0);
    assert(address_probe_next(&cursor, 3) == 1);
    assert(address_probe_next(&cursor, 3) == 2);
    assert(address_probe_next(&cursor, 3) == 0);
    const char *lan_pair[] = {"10.1.1.1:1", "10.2.2.2:1", "100.64.1.1:1"};
    const char *lan_name[] = {"10.1.1.1:1", "example:1", "100.64.1.1:1"};
    rotation_after_probe(lan_pair, 0);
    rotation_after_probe(lan_name, 0);
    rotation_after_probe(lan_pair, 1);
    rotation_after_probe(lan_name, 1);
    address_policy reset = {0};
    address_policy_network(&reset, 0);
    (void)address_policy_next(&reset, lan_pair, 3);
    address_policy_connected(&reset, ADDRESS_TUNNEL, 1);
    address_policy_probe(&reset, 0, 60001);
    assert(address_policy_next(&reset, lan_pair, 3) == 0);
    address_policy_connected(&reset, ADDRESS_LAN, 60002);
    assert(address_policy_next(&reset, lan_pair, 3) == 0);
    address_policy_failed(&reset, ADDRESS_LAN, 60003);
    assert(address_policy_next(&reset, lan_pair, 3) == 1);
    address_policy_probe(&reset, 0, 60004);
    address_policy_network(&reset, 60005);
    assert(address_policy_next(&reset, lan_pair, 3) == 0);
    address_policy_failed(&reset, ADDRESS_LAN, 60006);
    assert(address_policy_next(&reset, lan_pair, 3) == 1);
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
    assert(address_policy_next(&p, a, 3) == 2);
    assert(address_policy_next(&p, a, 3) == 1);
    assert(address_policy_next(&p, a, 3) == 0);
    assert(address_policy_next(&p, a, 3) == 2);
    address_policy_connected(&p, ADDRESS_TUNNEL, 1000);
    assert(!address_policy_probe_due(&p, 60999));
    assert(address_policy_probe_due(&p, 61000));
    address_policy_probe(&p, -1, 61000);
    assert(!address_policy_probe_due(&p, 180999));
    assert(address_policy_probe_due(&p, 181000));
    address_policy_probe(&p, 2, 181000);
    assert(address_policy_next(&p, a, 3) == 2);
    address_policy_failed(&p, ADDRESS_LAN, 181001);
    assert(address_policy_next(&p, a, 3) == 0);
    address_policy_connected(&p, ADDRESS_TUNNEL, 181002);
    assert(!address_policy_probe_due(&p, 481001));
    assert(address_policy_probe_due(&p, 481002));
    address_policy_probe(&p, -1, 481002);
    assert(address_policy_probe_due(&p, 1081002));
    address_policy_connected(&p, ADDRESS_TUNNEL, 2000000);
    assert(!address_policy_probe_due(&p, 2599999));
    assert(address_policy_probe_due(&p, 2600000));
    address_policy_network(&p, 1081000);
    assert(!address_policy_probe_due(&p, 2000000));
    assert(address_policy_next(&p, a, 3) == 2);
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
