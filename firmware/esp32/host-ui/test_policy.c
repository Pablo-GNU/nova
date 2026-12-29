#include "ui/net_policy.h"
#include <assert.h>
#include <stdio.h>
#include <string.h>

static wifi_credentials cred(char c)
{
    wifi_credentials v = {0};
    v.ssid_len = 1;
    v.ssid[0] = c;
    strcpy(v.password, "secret");
    return v;
}

static uint32_t next(net_policy *p, net_action expected)
{
    uint32_t g = 0;
    assert(net_policy_next(p, &g) == expected);
    assert(g);
    uint32_t unused = 0;
    assert(net_policy_next(p, &unused) == NET_ACTION_NONE);
    return g;
}

static void preserve_setup(void)
{
    net_policy p;
    wifi_networks n = {0};
    wifi_credentials old = cred('o');
    wifi_credentials newer = cred('n');
    net_policy_init(&p, NULL);
    assert(!net_policy_boot(&p) && p.state == NET_SETUP);
    assert(wifi_networks_add(&n, &old));
    net_policy_init(&p, &n);
    uint32_t g = net_policy_boot(&p);
    assert(g && p.state == NET_CONNECTING && !p.setup_attempt);
    next(&p, NET_ACTION_CONNECT);
    assert(!net_policy_success(&p, g + 1, 0));
    assert(net_policy_success(&p, g, 0));
    assert(p.state == NET_CONNECTED && p.backoff_seconds == 1);
    net_policy_open_setup(&p);
    assert(p.state == NET_SETUP);
    assert(net_policy_close(&p) == 0 && p.state == NET_CONNECTED);
    net_policy_open_setup(&p);
    assert(net_policy_failure(&p, g, 123));
    assert(p.state == NET_SETUP);
    uint32_t after_drop = net_policy_close(&p);
    assert(after_drop && p.state == NET_CONNECTING);
    next(&p, NET_ACTION_CONNECT);
    assert(net_policy_success(&p, after_drop, 0));
    net_policy_open_setup(&p);
    uint32_t setup = net_policy_connect(&p, &newer);
    assert(setup != after_drop && p.setup_attempt);
    next(&p, NET_ACTION_CONNECT);
    assert(!net_policy_success(&p, after_drop, 0));
    assert(p.saved.ssid[0] == 'o');
    assert(net_policy_failure(&p, setup, 900000));
    assert(p.state == NET_SETUP && p.saved.ssid[0] == 'o');
    setup = net_policy_connect(&p, &newer);
    next(&p, NET_ACTION_CONNECT);
    assert(net_policy_success(&p, setup, 0));
    assert(p.saved.ssid[0] == 'n');
    assert(net_policy_failure(&p, setup, 30000));
    assert(p.state == NET_CONNECTING);
    next(&p, NET_ACTION_CONNECT);
    net_policy_open_setup(&p);
    g = net_policy_close(&p);
    assert(g && p.state == NET_CONNECTING && !p.setup_attempt);
    assert(!net_policy_success(&p, setup, 0));
    net_policy_wipe(&p);
    wifi_networks_wipe(&n);
}

static void test_forget_online_close(void)
{
    wifi_networks n = {0};
    wifi_credentials a = cred('a');
    net_policy p;
    assert(wifi_networks_add(&n, &a));
    net_policy_init(&p, &n);
    net_policy_boot(&p);
    uint32_t g = next(&p, NET_ACTION_CONNECT);
    assert(net_policy_success(&p, g, 0));
    net_policy_open_setup(&p);
    assert(p.setup_online);
    assert(net_policy_forget(&p, a.ssid, a.ssid_len));
    for (size_t i = 0; i + 6 <= sizeof p; i++)
        assert(memcmp((const unsigned char *)&p + i, "secret", 6));
    assert(!p.has_saved && p.state == NET_SETUP && p.setup_online);
    assert(!net_policy_close(&p) && p.state == NET_CONNECTED && !p.has_saved);
    assert(!net_policy_success(&p, g, 1));
    assert(!p.networks.count);
    assert(net_policy_failure(&p, g, 100));
    assert(p.state == NET_SETUP && !p.has_saved && !p.networks.count);
    for (size_t i = 0; i + 6 <= sizeof p; i++)
        assert(memcmp((const unsigned char *)&p + i, "secret", 6));
    net_policy_wipe(&p);
    wifi_networks_wipe(&n);
}

static void test_refuse_open_twin(void)
{
    wifi_networks n = {0};
    wifi_credentials secured = cred('a');
    assert(wifi_networks_add(&n, &secured));
    net_policy p;
    net_policy_init(&p, &n);
    net_policy_boot(&p);
    net_policy_open_setup(&p);
    wifi_credentials open = secured;
    memset(open.password, 0, sizeof open.password);
    assert(!net_policy_connect(&p, &open) && p.state == NET_SETUP);
    assert(net_policy_connect(&p, &secured));
    net_policy_wipe(&p);
    wifi_networks open_saved = {0};
    assert(wifi_networks_add(&open_saved, &open));
    net_policy_init(&p, &open_saved);
    net_policy_boot(&p);
    net_policy_open_setup(&p);
    uint32_t generation = net_policy_connect(&p, &secured);
    assert(generation && net_policy_success(&p, generation, 0));
    assert(p.networks.items[0].password[0]);
    net_policy_wipe(&p);
    wifi_networks_wipe(&open_saved);
    wifi_networks_wipe(&n);
}

static void test_fast_drop_and_open_twin(void)
{
    wifi_networks n = {0};
    wifi_credentials a = cred('a');
    assert(wifi_networks_add(&n, &a));
    net_policy p;
    net_policy_init(&p, &n);
    net_policy_boot(&p);
    uint32_t g = next(&p, NET_ACTION_CONNECT);
    assert(net_policy_failure(&p, g, 20));
    uint32_t scan = next(&p, NET_ACTION_SCAN);
    wifi_ap open = {.ssid = {'a'}, .ssid_len = 1, .rssi = -10, .security = WIFI_OPEN};
    assert(net_policy_scan_result(&p, scan, &open, 1, 21));
    assert(p.state == NET_WAITING && p.retry_at_ms == 1021);
    net_policy_wipe(&p);
    net_policy_init(&p, &n);
    net_policy_boot(&p);
    g = next(&p, NET_ACTION_CONNECT);
    assert(net_policy_failure(&p, g, 20));
    scan = next(&p, NET_ACTION_SCAN);
    wifi_ap twin[] = {open, open};
    twin[0].rssi = -30;
    twin[1].rssi = -50; twin[1].security = WIFI_SECURED;
    assert(net_policy_scan_result(&p, scan, twin, 2, 21));
    g = next(&p, NET_ACTION_CONNECT);
    assert(p.saved.ssid[0] == 'a' && p.saved.password[0]);
    net_policy_wipe(&p);
    net_policy_init(&p, &n);
    net_policy_boot(&p);
    g = next(&p, NET_ACTION_CONNECT);
    assert(net_policy_success(&p, g, 0));
    assert(net_policy_failure(&p, g, 10));
    assert(p.state == NET_WAITING && p.retry_at_ms == 1010);
    for (unsigned delay = 2; delay <= 64; delay *= 2) {
        uint64_t now = p.retry_at_ms;
        assert(!net_policy_tick(&p, now - 1));
        net_policy_tick(&p, now);
        g = next(&p, NET_ACTION_CONNECT);
        assert(net_policy_success(&p, g, now));
        assert(net_policy_failure(&p, g, now + 1));
        unsigned wait = delay < 60 ? delay : 60;
        assert(p.retry_at_ms == now + 1 + 1000 * wait);
    }
    uint64_t stable = p.retry_at_ms;
    net_policy_tick(&p, stable);
    g = next(&p, NET_ACTION_CONNECT);
    assert(net_policy_success(&p, g, stable));
    net_policy_tick(&p, stable + 29999);
    assert(p.backoff_seconds == 60);
    net_policy_tick(&p, stable + 30000);
    assert(p.backoff_seconds == 1);
    assert(net_policy_failure(&p, g, stable + 30000));
    assert(p.state == NET_CONNECTING);
    net_policy_wipe(&p);
    wifi_networks_wipe(&n);
}

int main(void)
{
    test_refuse_open_twin();
    test_forget_online_close();
    test_fast_drop_and_open_twin();
    preserve_setup();
    wifi_networks n = {0};
    wifi_credentials a = cred('a');
    wifi_credentials b = cred('b');
    wifi_credentials c = cred('c');
    assert(wifi_networks_add(&n, &a));
    assert(wifi_networks_add(&n, &b));
    assert(wifi_networks_add(&n, &c));
    net_policy p;
    net_policy_init(&p, &n);
    uint8_t name[32];
    size_t name_len = 0;
    assert(net_policy_ssid_count(&p) == 3);
    assert(net_policy_saved_secured(&p, 0) == 1);
    p.networks.items[1].password[0] = 0;
    assert(net_policy_saved_secured(&p, 1) == 0);
    assert(net_policy_saved_secured(&p, 3) == 0);
    p.networks.items[1] = b;
    assert(net_policy_ssid_at(&p, 0, name, &name_len) && name_len == 1 && name[0] == 'c');
    assert(!net_policy_ssid_at(&p, 3, name, &name_len));
    net_policy_boot(&p);
    uint32_t g = next(&p, NET_ACTION_CONNECT);
    assert(p.saved.ssid[0] == 'c');
    assert(!net_policy_success(&p, g + 1, 0));
    assert(!net_policy_failure(&p, g + 1, 0));
    assert(net_policy_failure(&p, g, 0));
    uint32_t scan = next(&p, NET_ACTION_SCAN);
    assert(scan & NET_SCAN_AUTO);
    wifi_ap aps[] = {
        {.ssid = {'a'}, .ssid_len = 1, .rssi = -20, .security = WIFI_SECURED},
        {.ssid = {'b'}, .ssid_len = 1, .rssi = -60, .security = WIFI_SECURED},
        {.ssid = {'c'}, .ssid_len = 1, .rssi = -10, .security = WIFI_OPEN}
    };
    assert(!net_policy_scan_result(&p, scan + 1, aps, 3, 10));
    assert(net_policy_scan_result(&p, scan, aps, 3, 10));
    g = next(&p, NET_ACTION_CONNECT);
    assert(p.saved.ssid[0] == 'a');
    assert(net_policy_failure(&p, g, 20));
    g = next(&p, NET_ACTION_CONNECT);
    assert(p.saved.ssid[0] == 'b');
    assert(net_policy_failure(&p, g, 30));
    assert(p.state == NET_WAITING && p.retry_at_ms == 1030);
    assert(!net_policy_tick(&p, 1029));
    net_policy_open_setup(&p);
    assert(p.state == NET_SETUP);
    net_policy_close(&p);
    g = next(&p, NET_ACTION_CONNECT);
    assert(net_policy_failure(&p, g, 30));
    scan = next(&p, NET_ACTION_SCAN);
    assert(net_policy_scan_result(&p, scan, NULL, 0, 30));
    for (size_t i = 0; i < 3; i++) {
        g = next(&p, NET_ACTION_CONNECT);
        assert(net_policy_failure(&p, g, 30));
    }
    assert(p.retry_at_ms == 1030);
    for (unsigned delay = 2; delay <= 64; delay *= 2) {
        uint64_t now = p.retry_at_ms;
        net_policy_tick(&p, now);
        g = next(&p, NET_ACTION_CONNECT);
        assert(net_policy_failure(&p, g, now));
        scan = next(&p, NET_ACTION_SCAN);
        assert(net_policy_scan_result(&p, scan, NULL, 0, now));
        for (size_t i = 0; i < 3; i++) {
            g = next(&p, NET_ACTION_CONNECT);
            assert(p.saved.ssid[0] == "cba"[i]);
            assert(net_policy_failure(&p, g, now));
        }
        unsigned wait = delay < 60 ? delay : 60;
        assert(p.retry_at_ms == now + 1000 * wait);
    }
    net_policy_tick(&p, p.retry_at_ms);
    g = next(&p, NET_ACTION_CONNECT);
    assert(net_policy_success(&p, g, 0));
    assert(p.backoff_seconds == 60);
    net_policy_tick(&p, 30000);
    assert(p.backoff_seconds == 1);
    assert(net_policy_failure(&p, g, 30000));
    g = next(&p, NET_ACTION_CONNECT);
    net_policy_open_setup(&p);
    assert(!net_policy_success(&p, g, 0));
    g = net_policy_connect_saved(&p, (const uint8_t *)"a", 1);
    assert(g);
    next(&p, NET_ACTION_CONNECT);
    assert(net_policy_failure(&p, g, 0));
    assert(p.state == NET_SETUP);
    assert(wifi_networks_equal(&p.networks, &n));
    net_policy_close(&p);
    g = next(&p, NET_ACTION_CONNECT);
    assert(net_policy_failure(&p, g, 0));
    scan = next(&p, NET_ACTION_SCAN);
    net_policy_open_setup(&p);
    assert(!net_policy_scan_result(&p, scan, NULL, 0, 0));
    net_policy_close(&p);
    g = next(&p, NET_ACTION_CONNECT);
    assert(net_policy_success(&p, g, 0));
    assert(net_policy_forget(&p, (const uint8_t *)"c", 1));
    assert(p.state == NET_CONNECTED);
    assert(net_policy_failure(&p, g, 30000));
    next(&p, NET_ACTION_CONNECT);
    net_policy_wipe(&p);
    wifi_networks one = {0};
    assert(wifi_networks_add(&one, &a));
    net_policy_init(&p, &one);
    net_policy_boot(&p);
    g = next(&p, NET_ACTION_CONNECT);
    assert(net_policy_success(&p, g, 0));
    assert(net_policy_forget(&p, (const uint8_t *)"a", 1));
    assert(p.state == NET_CONNECTED && !p.has_saved);
    assert(net_policy_failure(&p, g, 30000));
    assert(p.state == NET_SETUP);
    wifi_networks_wipe(&one);
    net_policy_wipe(&p);
    wifi_networks_wipe(&n);
    puts("connection policy: PASS");
    return 0;
}
