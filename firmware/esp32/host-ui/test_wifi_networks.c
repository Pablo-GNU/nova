#include "ui/wifi_networks.h"
#include <assert.h>
#include <stdio.h>
#include <string.h>

static void fix_checksum(uint8_t *b)
{
    uint32_t v = 2166136261u;
    for (size_t i = 0; i < WIFI_NETWORKS_BLOB_SIZE - 4; i++) v = (v ^ b[i]) * 16777619u;
    for (unsigned i = 0; i < 4; i++) b[WIFI_NETWORKS_BLOB_SIZE - 4 + i] = (uint8_t)(v >> (8*i));
}

int main(void)
{
    wifi_networks n = {0}, loaded = {0};
    wifi_credentials c = {0};
    uint8_t blob[WIFI_NETWORKS_BLOB_SIZE];
    uint32_t replaced = 0;
    assert(wifi_networks_count(&n) == 0);
    for (unsigned i = 0; i < 9; i++) {
        c.ssid[0] = (uint8_t)('a' + i);
        c.ssid_len = 1;
        c.password[0] = 'x';
        c.password[1] = 0;
        assert(wifi_networks_add(&n, &c));
        assert(wifi_networks_count(&n) == (i < 8 ? i + 1 : 8));
    }
    assert(n.items[0].ssid[0] == 'i' && n.items[7].ssid[0] == 'b');
    c.ssid[0] = 'd';
    c.password[0] = 'y';
    assert(wifi_networks_add(&n, &c));
    assert(n.items[0].ssid[0] == 'd' && n.items[0].password[0] == 'y');
    assert(wifi_networks_count(&n) == 8);
    assert(wifi_networks_encode(&n, 0x12345678u, blob, sizeof blob));
    assert(wifi_networks_decode(&loaded, &replaced, blob, sizeof blob));
    assert(replaced == 0x12345678u && loaded.items[0].ssid[0] == 'd');
    blob[0] = 1;
    fix_checksum(blob);
    assert(!wifi_networks_decode(&loaded, &replaced, blob, sizeof blob));
    assert(wifi_networks_encode(&n, 0, blob, sizeof blob));
    memcpy(blob + 2 + WIFI_CREDENTIAL_BLOB_SIZE, blob + 2, WIFI_CREDENTIAL_BLOB_SIZE);
    fix_checksum(blob);
    assert(!wifi_networks_decode(&loaded, &replaced, blob, sizeof blob));
    assert(wifi_networks_encode(&n, 0, blob, sizeof blob));
    blob[1] = 9;
    fix_checksum(blob);
    assert(!wifi_networks_decode(&loaded, &replaced, blob, sizeof blob));
    assert(wifi_networks_encode(&n, 0, blob, sizeof blob));
    assert(!wifi_networks_decode(&loaded, &replaced, blob, sizeof blob - 1));
    blob[0]++;
    assert(!wifi_networks_decode(&loaded, &replaced, blob, sizeof blob));
    blob[0]--;
    blob[12] ^= 1;
    assert(!wifi_networks_decode(&loaded, &replaced, blob, sizeof blob));
    assert(wifi_networks_remove(&n, (const uint8_t *)"d", 1));
    assert(wifi_networks_count(&n) == 7);
    wifi_networks_wipe(&n);
    assert(wifi_networks_count(&n) == 0);
    assert(!wifi_networks_merge(&n, NULL));
    c.ssid[0] = 'z';
    assert(wifi_networks_merge(&n, &c));
    assert(!wifi_networks_merge(&n, &c));
    assert(wifi_networks_find(&n, (const uint8_t *)"z", 1));
    assert(wifi_networks_encode(&n, 0, blob, sizeof blob));
    assert(wifi_networks_decode(&loaded, &replaced, blob, sizeof blob));
    assert(wifi_networks_equal(&n, &loaded));
    c.password[0] = 'q';
    assert(wifi_networks_merge(&n, &c));
    assert(!wifi_networks_equal(&n, &loaded));
    wifi_credentials other = c;
    other.ssid[0] = 'w';
    assert(wifi_networks_add(&n, &other));
    assert(wifi_networks_merge(&n, &c));
    assert(n.items[0].ssid[0] == 'z' && n.items[1].ssid[0] == 'w');
    assert(!wifi_networks_merge(&n, &c));
    puts("wifi networks: PASS");
    return 0;
}
