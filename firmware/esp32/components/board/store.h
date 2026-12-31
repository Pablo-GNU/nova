#ifndef BOARD_STORE_H
#define BOARD_STORE_H
#include "ui/wifi_networks.h"
#include "nova/quiet.h"
#include "nova/zone.h"

/* Unavailable storage is treated as empty and is never erased automatically. */
int store_init(void);
int store_load_networks(wifi_networks *out);
typedef enum { STORE_NOT_SAVED = 0, STORE_SAVED = 1 } store_save_result;
store_save_result store_save_networks(const wifi_networks *networks);
int store_forget_network(const wifi_networks *current, const uint8_t *ssid, size_t len);
int store_load_volume(unsigned *volume, unsigned *restore);
int store_save_volume(unsigned volume, unsigned restore);
int store_load_muted(int *muted);
int store_save_muted(int muted);
int store_load_style(int *gentleman);
int store_save_style(int gentleman);
int store_save_quiet(const nova_quiet_config *config);
int store_load_quiet(nova_quiet_config *config);
int store_save_zone(const char *rule);
int store_load_zone(char out[NOVA_ZONE_RULE_MAX + 1]);
#endif
