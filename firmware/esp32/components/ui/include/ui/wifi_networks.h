#ifndef UI_WIFI_NETWORKS_H
#define UI_WIFI_NETWORKS_H
#include "ui/wifi_portable.h"
#define WIFI_NETWORKS_LIMIT 8
#define WIFI_NETWORKS_BLOB_SIZE (2 + WIFI_NETWORKS_LIMIT * WIFI_CREDENTIAL_BLOB_SIZE + 8)
typedef struct { wifi_credentials items[WIFI_NETWORKS_LIMIT]; size_t count; } wifi_networks;
size_t wifi_networks_count(const wifi_networks *n);
int wifi_networks_add(wifi_networks *n, const wifi_credentials *c);
int wifi_networks_remove(wifi_networks *n, const uint8_t *ssid, size_t len);
int wifi_networks_encode(const wifi_networks *n, uint32_t replaced, uint8_t *blob, size_t size);
int wifi_networks_decode(wifi_networks *n, uint32_t *replaced, const uint8_t *blob, size_t size);
uint32_t wifi_networks_fingerprint(const uint8_t *data, size_t size);
int wifi_networks_merge(wifi_networks *n, const wifi_credentials *legacy);
int wifi_networks_equal(const wifi_networks *a, const wifi_networks *b);
const wifi_credentials *wifi_networks_find(const wifi_networks *n, const uint8_t *ssid, size_t len);
void wifi_networks_wipe(wifi_networks *n);
#endif
