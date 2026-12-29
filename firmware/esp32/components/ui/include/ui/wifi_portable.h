#ifndef UI_WIFI_PORTABLE_H
#define UI_WIFI_PORTABLE_H
#include "ui/wifi_setup.h"
#define WIFI_CREDENTIAL_BLOB_SIZE 99
typedef struct {
    uint8_t ssid[32];
    uint8_t ssid_len;
    char password[64];
} wifi_credentials;
int wifi_credentials_encode(uint8_t *blob, size_t size, const wifi_credentials *credentials);
int wifi_credentials_decode(wifi_credentials *credentials, const uint8_t *blob, size_t size);
void wifi_scan_merge(wifi_ap *entries, size_t *count, size_t capacity, const wifi_ap *ap);
int wifi_auth_security(int mode);
wifi_error wifi_disconnect_error(int reason);
int wifi_disconnect_is_stale(int reason, int connecting);
#endif
