#include "ui/wifi_portable.h"
#include <string.h>

/* Version, SSID length, password length, 32 SSID bytes, 64 password bytes. */
int wifi_credentials_encode(uint8_t *blob, size_t size, const wifi_credentials *c)
{
    size_t password_len = 0;
    if (!blob || !c || size != WIFI_CREDENTIAL_BLOB_SIZE || !c->ssid_len ||
        c->ssid_len > 32) return 0;
    while (password_len < 64 && c->password[password_len]) password_len++;
    if (password_len > 63) return 0;
    memset(blob, 0, size);
    blob[0] = 1;
    blob[1] = c->ssid_len;
    blob[2] = (uint8_t)password_len;
    memcpy(blob + 3, c->ssid, c->ssid_len);
    memcpy(blob + 35, c->password, password_len);
    return 1;
}

int wifi_credentials_decode(wifi_credentials *c, const uint8_t *blob, size_t size)
{
    if (!c || !blob || size != WIFI_CREDENTIAL_BLOB_SIZE || blob[0] != 1 ||
        blob[1] == 0 || blob[1] > 32 || blob[2] > 63) return 0;
    for (size_t i = blob[1]; i < 32; i++) {
        if (blob[3 + i]) return 0;
    }
    for (size_t i = 0; i < blob[2]; i++) {
        if (!blob[35 + i]) return 0;
    }
    for (size_t i = blob[2]; i < 64; i++) {
        if (blob[35 + i]) return 0;
    }
    memset(c, 0, sizeof *c);
    c->ssid_len = blob[1];
    memcpy(c->ssid, blob + 3, c->ssid_len);
    memcpy(c->password, blob + 35, blob[2]);
    return 1;
}

void wifi_scan_merge(wifi_ap *entries, size_t *count, size_t capacity, const wifi_ap *ap)
{
    if (!entries || !count || !ap || !ap->ssid_len || ap->ssid_len > 32 || *count > capacity) return;
    for (size_t i = 0; i < *count; i++) {
        if (entries[i].ssid_len == ap->ssid_len && entries[i].security == ap->security &&
            !memcmp(entries[i].ssid, ap->ssid, ap->ssid_len)) {
            if (ap->rssi > entries[i].rssi) entries[i] = *ap;
            return;
        }
    }
    if (*count < capacity) { entries[(*count)++] = *ap; return; }
    if (!capacity) return;
    size_t weakest = 0;
    for (size_t i = 1; i < *count; i++)
        if (entries[i].rssi < entries[weakest].rssi) weakest = i;
    if (ap->rssi > entries[weakest].rssi) entries[weakest] = *ap;
}

/* Values match ESP-IDF 5.4.3; the future driver must assert its enum values. */
int wifi_auth_security(int mode)
{
    switch (mode) {
    case 0: return WIFI_OPEN;
    case 3: case 4: case 6: case 7: case 11: case 12: return WIFI_SECURED;
    default: return WIFI_UNSUPPORTED;
    }
}

int wifi_disconnect_is_stale(int reason, int connecting)
{
    return connecting && reason == 8;
}

wifi_error wifi_disconnect_error(int reason)
{
    switch (reason) {
    case 2: case 14: case 15: case 16: case 23: case 202: case 204:
        return WIFI_BAD_PASSWORD;
    case 201: case 210: case 211: case 212:
        return WIFI_NOT_FOUND;
    default:
        return WIFI_TIMEOUT;
    }
}
