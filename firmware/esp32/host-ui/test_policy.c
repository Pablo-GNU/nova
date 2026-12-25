#include "ui/net_policy.h"
#include <assert.h>
#include <stdio.h>
#include <string.h>

int main(void)
{
    wifi_credentials old = {0};
    wifi_credentials newer = {0};
    old.ssid_len = 3;
    memcpy(old.ssid, "old", 3);
    newer.ssid_len = 3;
    memcpy(newer.ssid, "new", 3);
    net_policy p;
    net_policy_init(&p, NULL);
    assert(net_policy_boot(&p) == 0 && p.state == NET_SETUP);
    net_policy_init(&p, &old);
    uint32_t g = net_policy_boot(&p);
    assert(g && p.state == NET_CONNECTING && !p.setup_attempt);
    assert(!net_policy_success(&p, g + 1));
    assert(net_policy_failure(&p, g, 100));
    assert(p.state == NET_WAITING && p.retry_at_ms == 1100);
    assert(net_policy_tick(&p, 1099) == 0);
    for (unsigned delay = 2; delay <= 64; delay *= 2) {
        g = net_policy_tick(&p, p.retry_at_ms);
        assert(g && p.state == NET_CONNECTING);
        uint64_t now = p.retry_at_ms;
        assert(net_policy_failure(&p, g, now));
        unsigned expected = delay < 60 ? delay : 60;
        assert(p.retry_at_ms == now + expected * 1000);
    }
    g = net_policy_tick(&p, p.retry_at_ms);
    assert(net_policy_success(&p, g));
    assert(p.state == NET_CONNECTED && p.backoff_seconds == 1);
    net_policy_open_setup(&p);
    assert(p.state == NET_SETUP);
    assert(net_policy_close(&p) == 0 && p.state == NET_CONNECTED);
    net_policy_open_setup(&p);
    assert(net_policy_failure(&p, g, 123));
    assert(p.state == NET_SETUP);
    uint32_t after_drop = net_policy_close(&p);
    assert(after_drop && p.state == NET_CONNECTING);
    assert(net_policy_success(&p, after_drop));
    g = after_drop;
    net_policy_open_setup(&p);
    uint32_t setup = net_policy_connect(&p, &newer);
    assert(setup != g && p.setup_attempt);
    assert(!net_policy_success(&p, g));
    assert(!memcmp(p.saved.ssid, "old", 3));
    assert(net_policy_failure(&p, setup, 900000));
    assert(p.state == NET_SETUP && !memcmp(p.saved.ssid, "old", 3));
    setup = net_policy_connect(&p, &newer);
    assert(net_policy_success(&p, setup));
    assert(!memcmp(p.saved.ssid, "new", 3));
    assert(net_policy_failure(&p, setup, 123));
    assert(p.state == NET_WAITING && p.retry_at_ms == 1123);
    net_policy_open_setup(&p);
    g = net_policy_close(&p);
    assert(g && p.state == NET_CONNECTING && !p.setup_attempt);
    assert(!net_policy_success(&p, setup));
    net_policy_wipe(&p);
    puts("connection policy: PASS");
    return 0;
}
