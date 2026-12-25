#ifndef UI_NET_POLICY_H
#define UI_NET_POLICY_H
#include "ui/wifi_portable.h"

typedef enum {
    NET_BOOT, NET_SETUP, NET_CONNECTING, NET_CONNECTED, NET_WAITING
} net_state;

typedef struct {
    net_state state;
    wifi_credentials saved;
    wifi_credentials pending;
    int has_saved;
    int setup_attempt;
    int setup_online;
    uint32_t generation;
    unsigned backoff_seconds;
    uint64_t retry_at_ms;
} net_policy;

void net_policy_init(net_policy *p, const wifi_credentials *saved);
uint32_t net_policy_boot(net_policy *p);
void net_policy_open_setup(net_policy *p);
uint32_t net_policy_connect(net_policy *p, const wifi_credentials *credentials);
uint32_t net_policy_close(net_policy *p);
int net_policy_success(net_policy *p, uint32_t generation);
int net_policy_failure(net_policy *p, uint32_t generation, uint64_t now_ms);
uint32_t net_policy_tick(net_policy *p, uint64_t now_ms);
void net_policy_wipe(net_policy *p);
#endif
