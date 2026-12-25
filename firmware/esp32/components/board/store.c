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

int store_load(wifi_credentials *out)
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

int store_save(const wifi_credentials *credentials)
{
    uint8_t blob[WIFI_CREDENTIAL_BLOB_SIZE] = {0};
    nvs_handle_t handle;
    int saved = 0;
    if (available && wifi_credentials_encode(blob, sizeof blob, credentials) &&
        nvs_open("wifi", NVS_READWRITE, &handle) == ESP_OK) {
        esp_err_t error = nvs_set_blob(handle, "credentials", blob, sizeof blob);
        if (error == ESP_OK) error = nvs_commit(handle);
        saved = error == ESP_OK;
        nvs_close(handle);
    }
    clear(blob, sizeof blob);
    if (!saved) ESP_LOGW("store", "Could not save credentials");
    return saved;
}
