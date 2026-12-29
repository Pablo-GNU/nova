#include "store.h"
#include <string.h>
#include "esp_log.h"
#include "nvs.h"
#include "nvs_flash.h"

static int available;

static void clear(void *data, size_t size)
{
    volatile unsigned char *p = data;
    for (size_t i = 0; i < size; i++) p[i] = 0;
}

int store_init(void)
{
    esp_err_t error = nvs_flash_init();
    available = error == ESP_OK;
    if (!available) ESP_LOGW("store", "Credential storage unavailable");
    return available;
}

static int store_load(wifi_credentials *out)
{
    uint8_t blob[WIFI_CREDENTIAL_BLOB_SIZE] = {0};
    size_t length = sizeof blob;
    nvs_handle_t handle;
    int found = 0;
    memset(out, 0, sizeof *out);
    if (!available) return 0;
    if (nvs_open("wifi", NVS_READONLY, &handle) == ESP_OK) {
        if (nvs_get_blob(handle, "credentials", blob, &length) == ESP_OK) {
            found = wifi_credentials_decode(out, blob, length);
        }
        nvs_close(handle);
    }
    clear(blob, sizeof blob);
    return found;
}

static uint8_t networks_blob[WIFI_NETWORKS_BLOB_SIZE];
static wifi_networks stored_networks;

int store_load_networks(wifi_networks *out)
{
    if (!out) return 0;
    wifi_networks_wipe(out);
    nvs_handle_t handle;
    if (available && nvs_open("wifi", NVS_READONLY, &handle) == ESP_OK) {
        size_t length = sizeof networks_blob;
        if (nvs_get_blob(handle, "networks", networks_blob, &length) == ESP_OK)
            (void)wifi_networks_decode(out, networks_blob, length);
        nvs_close(handle);
    }
    clear(networks_blob, sizeof networks_blob);
    wifi_credentials legacy = {0};
    if (store_load(&legacy)) (void)wifi_networks_merge(out, &legacy);
    clear(&legacy, sizeof legacy);
    return out->count != 0;
}

static int readable_or_damaged(esp_err_t error)
{
    return error == ESP_OK || error == ESP_ERR_NVS_NOT_FOUND ||
        error == ESP_ERR_NVS_INVALID_LENGTH || error == ESP_ERR_NVS_TYPE_MISMATCH;
}

/* Returns -1 on a storage error, 0 for different records, or 1 for a match. */
static int records_match(const wifi_networks *networks)
{
    uint8_t expected[WIFI_CREDENTIAL_BLOB_SIZE] = {0};
    uint8_t actual[WIFI_CREDENTIAL_BLOB_SIZE] = {0};
    nvs_handle_t handle;
    int equal = 0;
    if (networks->count && !wifi_credentials_encode(expected, sizeof expected, &networks->items[0])) return -1;
    esp_err_t open_error = nvs_open("wifi", NVS_READONLY, &handle);
    if (open_error == ESP_OK) {
        size_t length = sizeof networks_blob;
        esp_err_t list_error = nvs_get_blob(handle, "networks", networks_blob, &length);
        int list_ok = list_error == ESP_OK &&
            wifi_networks_decode(&stored_networks, networks_blob, length) &&
            wifi_networks_equal(&stored_networks, networks);
        length = sizeof actual;
        esp_err_t error = nvs_get_blob(handle, "credentials", actual, &length);
        int legacy_ok = networks->count ?
            error == ESP_OK && length == sizeof actual && !memcmp(actual, expected, sizeof actual) :
            error == ESP_ERR_NVS_NOT_FOUND;
        equal = readable_or_damaged(list_error) && readable_or_damaged(error) ?
            list_ok && legacy_ok : -1;
        nvs_close(handle);
    } else if (open_error != ESP_ERR_NVS_NOT_FOUND) {
        equal = -1;
    }
    wifi_networks_wipe(&stored_networks);
    clear(networks_blob, sizeof networks_blob);
    clear(expected, sizeof expected);
    clear(actual, sizeof actual);
    return equal;
}

int store_save_networks(const wifi_networks *networks)
{
    if (!available || !networks || networks->count > WIFI_NETWORKS_LIMIT) return 0;
    int match = records_match(networks);
    if (match < 0) return 0;
    if (match) return 1;
    if (!wifi_networks_encode(networks, networks_blob, sizeof networks_blob)) return 0;
    uint8_t legacy[WIFI_CREDENTIAL_BLOB_SIZE] = {0};
    if (networks->count && !wifi_credentials_encode(legacy, sizeof legacy, &networks->items[0])) {
        clear(networks_blob, sizeof networks_blob); return 0;
    }
    nvs_handle_t handle;
    esp_err_t error = nvs_open("wifi", NVS_READWRITE, &handle);
    if (error == ESP_OK) {
        /* Legacy first: after a power cut, boot merge recovers the newest network. */
        error = networks->count ? nvs_set_blob(handle, "credentials", legacy, sizeof legacy) : nvs_erase_key(handle, "credentials");
        if (!networks->count && error == ESP_ERR_NVS_NOT_FOUND) error = ESP_OK;
        if (error == ESP_OK) error = nvs_set_blob(handle, "networks", networks_blob, sizeof networks_blob);
        if (error == ESP_OK) error = nvs_commit(handle);
        nvs_close(handle);
    }
    clear(legacy, sizeof legacy); clear(networks_blob, sizeof networks_blob);
    return error == ESP_OK;
}

int store_load_volume(unsigned *volume)
{
    if (!available || !volume) return 0;
    nvs_handle_t handle;
    if (nvs_open("audio", NVS_READONLY, &handle) != ESP_OK) return 0;
    uint8_t value = 0;
    esp_err_t error = nvs_get_u8(handle, "volume", &value);
    nvs_close(handle);
    if (error != ESP_OK || value > 100) return 0;
    *volume = value;
    return 1;
}

int store_save_volume(unsigned volume)
{
    if (!available || volume > 100) return 0;
    nvs_handle_t handle;
    if (nvs_open("audio", NVS_READWRITE, &handle) != ESP_OK) return 0;
    esp_err_t error = nvs_set_u8(handle, "volume", (uint8_t)volume);
    if (error == ESP_OK) error = nvs_commit(handle);
    nvs_close(handle);
    if (error != ESP_OK) ESP_LOGW("store", "Could not save volume");
    return error == ESP_OK;
}

int store_load_muted(int *muted)
{
    if (!available || !muted) {
        return 0;
    }
    nvs_handle_t handle;
    if (nvs_open("audio", NVS_READONLY, &handle) != ESP_OK) {
        return 0;
    }
    uint8_t value = 0;
    esp_err_t error = nvs_get_u8(handle, "muted", &value);
    nvs_close(handle);
    if (error != ESP_OK || value > 1) {
        return 0;
    }
    *muted = value;
    return 1;
}

int store_save_muted(int muted)
{
    if (!available) {
        return 0;
    }
    nvs_handle_t handle;
    if (nvs_open("audio", NVS_READWRITE, &handle) != ESP_OK) {
        return 0;
    }
    esp_err_t error = nvs_set_u8(handle, "muted", (uint8_t)!!muted);
    if (error == ESP_OK) {
        error = nvs_commit(handle);
    }
    nvs_close(handle);
    if (error != ESP_OK) {
        ESP_LOGW("store", "Could not save mute");
    }
    return error == ESP_OK;
}

int store_load_style(int *gentleman)
{
    if (!available || !gentleman) {
        return 0;
    }
    nvs_handle_t handle;
    if (nvs_open("ui", NVS_READONLY, &handle) != ESP_OK) {
        return 0;
    }
    uint8_t value = 0;
    esp_err_t error = nvs_get_u8(handle, "style", &value);
    nvs_close(handle);
    if (error != ESP_OK || value > 1) {
        return 0;
    }
    *gentleman = value;
    return 1;
}

int store_save_style(int gentleman)
{
    if (!available) {
        return 0;
    }
    nvs_handle_t handle;
    if (nvs_open("ui", NVS_READWRITE, &handle) != ESP_OK) {
        return 0;
    }
    esp_err_t error = nvs_set_u8(handle, "style", (uint8_t)!!gentleman);
    if (error == ESP_OK) {
        error = nvs_commit(handle);
    }
    nvs_close(handle);
    return error == ESP_OK;
}

int store_load_quiet(nova_quiet_config *config)
{
    static uint8_t blob[NOVA_QUIET_ENCODED_MAX];
    if (!available || !config) {
        return 0;
    }
    nvs_handle_t handle;
    if (nvs_open("ui", NVS_READONLY, &handle) != ESP_OK) {
        return 0;
    }
    size_t length = sizeof(blob);
    esp_err_t error = nvs_get_blob(handle, "quiet", blob, &length);
    nvs_close(handle);
    return error == ESP_OK && nova_quiet_decode(config, blob, length) == 0;
}

int store_save_quiet(const nova_quiet_config *config)
{
    static uint8_t blob[NOVA_QUIET_ENCODED_MAX];
    if (!available || !config) {
        return 0;
    }
    int length = nova_quiet_encode(config, blob, sizeof(blob));
    if (length < 0) {
        return 0;
    }
    nvs_handle_t handle;
    if (nvs_open("ui", NVS_READWRITE, &handle) != ESP_OK) {
        return 0;
    }
    esp_err_t error = nvs_set_blob(handle, "quiet", blob, (size_t)length);
    if (error == ESP_OK) {
        error = nvs_commit(handle);
    }
    nvs_close(handle);
    return error == ESP_OK;
}

