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
