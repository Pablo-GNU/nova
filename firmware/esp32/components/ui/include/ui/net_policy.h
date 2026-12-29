#ifndef UI_NET_POLICY_H
#define UI_NET_POLICY_H
#include "ui/wifi_networks.h"
#define NET_SCAN_AUTO 0x80000000u

typedef enum { NET_BOOT, NET_SETUP, NET_CONNECTING, NET_CONNECTED, NET_WAITING, NET_SCANNING } net_state;
typedef enum { NET_ACTION_NONE, NET_ACTION_CONNECT, NET_ACTION_SCAN } net_action;
typedef struct {
    net_state state;
    wifi_credentials saved, pending;
    wifi_networks networks;
    int has_saved, setup_attempt, setup_online;
    uint32_t generation;
    unsigned backoff_seconds;
    uint64_t retry_at_ms;
    uint64_t connected_at_ms;
    uint8_t candidates[WIFI_NETWORKS_LIMIT];
    size_t candidate_count, candidate_next;
    int after_scan;
    net_action action;
} net_policy;
void net_policy_init(net_policy *p, const wifi_networks *networks);
uint32_t net_policy_boot(net_policy *p);
void net_policy_open_setup(net_policy *p);
uint32_t net_policy_connect(net_policy *p, const wifi_credentials *credentials);
uint32_t net_policy_connect_saved(net_policy *p, const uint8_t *ssid, size_t len);
int net_policy_forget(net_policy *p, const uint8_t *ssid, size_t len);
size_t net_policy_ssid_count(const net_policy *p);
int net_policy_saved_secured(const net_policy *p, size_t index);
int net_policy_ssid_at(const net_policy *p, size_t index, uint8_t ssid[32], size_t *len);
uint32_t net_policy_close(net_policy *p);
int net_policy_success(net_policy *p, uint32_t generation, uint64_t now_ms);
int net_policy_failure(net_policy *p, uint32_t generation, uint64_t now_ms);
uint32_t net_policy_tick(net_policy *p, uint64_t now_ms);
int net_policy_scan_result(net_policy *p, uint32_t generation, const wifi_ap *aps, size_t count, uint64_t now_ms);
net_action net_policy_next(net_policy *p, uint32_t *generation);
void net_policy_wipe(net_policy *p);
#endif
