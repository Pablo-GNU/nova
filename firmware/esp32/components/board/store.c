#include "store.h"
#include <string.h>
#include "esp_log.h"
#include "nvs.h"
#include "nvs_flash.h"

static int available;
static int load_uncertain;
static wifi_networks visible_at_load;
static wifi_networks policy_seen;
static wifi_networks pending_removed;
static wifi_networks checkpoint;
static wifi_networks merge_buffer;
static int readable_or_damaged(esp_err_t error);

static void clear(void *data, size_t size)
{
    volatile unsigned char *p = data;
    for (size_t i = 0; i < size; i++) p[i] = 0;
}

static void strip_passwords(wifi_networks *networks)
{
    for (size_t i = 0; i < networks->count; i++)
        clear(networks->items[i].password, sizeof networks->items[i].password);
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
    if (!available) {
        load_uncertain = 1;
        return 0;
    }
    esp_err_t error = nvs_open("wifi", NVS_READONLY, &handle);
    if (error == ESP_OK) {
        error = nvs_get_blob(handle, "credentials", blob, &length);
        if (error == ESP_OK) found = wifi_credentials_decode(out, blob, length);
        if (!readable_or_damaged(error)) load_uncertain = 1;
        nvs_close(handle);
    } else if (error != ESP_ERR_NVS_NOT_FOUND) {
        load_uncertain = 1;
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
    load_uncertain = !available;
    nvs_handle_t handle;
    if (available) {
        esp_err_t error = nvs_open("wifi", NVS_READONLY, &handle);
        if (error == ESP_OK) {
            size_t length = sizeof networks_blob;
            error = nvs_get_blob(handle, "networks", networks_blob, &length);
            if (error == ESP_OK) (void)wifi_networks_decode(out, networks_blob, length);
            if (!readable_or_damaged(error)) load_uncertain = 1;
            nvs_close(handle);
        } else if (error != ESP_ERR_NVS_NOT_FOUND) {
            load_uncertain = 1;
        }
    }
    clear(networks_blob, sizeof networks_blob);
    wifi_credentials legacy = {0};
    if (store_load(&legacy)) (void)wifi_networks_merge(out, &legacy);
    clear(&legacy, sizeof legacy);
    wifi_networks_wipe(&visible_at_load);
    visible_at_load = *out;
    strip_passwords(&visible_at_load);
    wifi_networks_wipe(&policy_seen);
    policy_seen = *out;
    strip_passwords(&policy_seen);
    wifi_networks_wipe(&pending_removed);
    wifi_networks_wipe(&checkpoint);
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

/* -1 means the old record cannot safely be overwritten; 1 needs a list checkpoint. */
static int checkpoint_needed(const wifi_networks *networks)
{
    nvs_handle_t handle;
    esp_err_t error = nvs_open("wifi", NVS_READONLY, &handle);
    if (error == ESP_ERR_NVS_NOT_FOUND) return 0;
    if (error != ESP_OK) return -1;
    uint8_t blob[WIFI_CREDENTIAL_BLOB_SIZE] = {0};
    wifi_credentials old = {0};
    size_t len = sizeof blob;
    error = nvs_get_blob(handle, "credentials", blob, &len);
    if (!readable_or_damaged(error)) { nvs_close(handle); return -1; }
    int valid = error == ESP_OK && wifi_credentials_decode(&old, blob, len);
    clear(blob, sizeof blob);
    if (!valid) { nvs_close(handle); clear(&old, sizeof old); return 0; }
    const wifi_credentials *retained = wifi_networks_find(networks, old.ssid, old.ssid_len);
    int same = retained && !strncmp(retained->password, old.password, sizeof old.password);
    int result = 0;
    if (same) {
        len = sizeof networks_blob;
        error = nvs_get_blob(handle, "networks", networks_blob, &len);
        if (!readable_or_damaged(error)) result = -1;
        else {
            wifi_networks_wipe(&stored_networks);
            if (error == ESP_OK) (void)wifi_networks_decode(&stored_networks, networks_blob, len);
            const wifi_credentials *listed = wifi_networks_find(&stored_networks, old.ssid, old.ssid_len);
            if (!listed || strncmp(listed->password, old.password, sizeof old.password)) result = 1;
            wifi_networks_wipe(&stored_networks);
        }
        clear(networks_blob, sizeof networks_blob);
    }
    nvs_close(handle);
    clear(&old, sizeof old);
    return result;
}

static store_save_result save_networks(const wifi_networks *networks)
{
    if (!available || !networks || networks->count > WIFI_NETWORKS_LIMIT) return 0;
    if (load_uncertain) {
        for (size_t i = 0; i < policy_seen.count; i++) {
            const wifi_credentials *old = &policy_seen.items[i];
            if (!wifi_networks_find(networks, old->ssid, old->ssid_len) &&
                (wifi_networks_find(&visible_at_load, old->ssid, old->ssid_len) ||
                 wifi_networks_find(&checkpoint, old->ssid, old->ssid_len)))
                (void)wifi_networks_add(&pending_removed, old);
        }
        for (size_t i = 0; i < networks->count; i++) {
            const wifi_credentials *current = &networks->items[i];
            (void)wifi_networks_remove(&pending_removed, current->ssid, current->ssid_len);
        }
        wifi_networks_wipe(&policy_seen);
        policy_seen = *networks;
        strip_passwords(&policy_seen);
    }
    int match = records_match(networks);
    if (match > 0) return 1;
    int write_list = 1;
    int write_legacy = 1;
    int unknown_legacy = 0;
    if (load_uncertain) {
        wifi_networks_wipe(&merge_buffer);
        nvs_handle_t reader;
        esp_err_t error = nvs_open("wifi", NVS_READONLY, &reader);
        if (error == ESP_OK) {
            size_t length = sizeof networks_blob;
            error = nvs_get_blob(reader, "networks", networks_blob, &length);
            if (error == ESP_OK) (void)wifi_networks_decode(&merge_buffer, networks_blob, length);
            uint8_t legacy_blob[WIFI_CREDENTIAL_BLOB_SIZE] = {0};
            wifi_credentials legacy = {0};
            size_t legacy_length = sizeof legacy_blob;
            esp_err_t legacy_error = nvs_get_blob(reader, "credentials", legacy_blob, &legacy_length);
            if (legacy_error == ESP_OK && wifi_credentials_decode(&legacy, legacy_blob, legacy_length)) {
                unknown_legacy = !wifi_networks_find(networks, legacy.ssid, legacy.ssid_len) &&
                    !wifi_networks_find(&pending_removed, legacy.ssid, legacy.ssid_len);
                (void)wifi_networks_merge(&merge_buffer, &legacy);
            }
            if (!readable_or_damaged(legacy_error)) write_legacy = 0;
            clear(&legacy, sizeof legacy);
            clear(legacy_blob, sizeof legacy_blob);
            nvs_close(reader);
        } else if (error != ESP_ERR_NVS_NOT_FOUND) {
            write_legacy = 0;
        }
        clear(networks_blob, sizeof networks_blob);
        if (!readable_or_damaged(error)) {
            write_list = 0;
            if (unknown_legacy) write_legacy = 0;
        } else {
            for (size_t i = 0; i < visible_at_load.count; i++) {
                const wifi_credentials *old = &visible_at_load.items[i];
                if (!wifi_networks_find(networks, old->ssid, old->ssid_len))
                    (void)wifi_networks_remove(&merge_buffer, old->ssid, old->ssid_len);
            }
            for (size_t i = 0; i < pending_removed.count; i++) {
                const wifi_credentials *removed = &pending_removed.items[i];
                (void)wifi_networks_remove(&merge_buffer, removed->ssid, removed->ssid_len);
            }
            for (size_t i = networks->count; i > 0; i--)
                (void)wifi_networks_add(&merge_buffer, &networks->items[i - 1]);
            networks = &merge_buffer;
        }
    }
    int prewrite = 0;
    if (write_legacy) {
        int needed = checkpoint_needed(networks);
        if (needed < 0 || (needed && !write_list)) write_legacy = 0;
        else prewrite = needed;
    }
    if (!write_list && !write_legacy) {
        wifi_networks_wipe(&merge_buffer);
        return STORE_NOT_SAVED;
    }
    if (write_list && !wifi_networks_encode(networks, networks_blob, sizeof networks_blob)) {
        wifi_networks_wipe(&merge_buffer);
        return 0;
    }
    uint8_t legacy[WIFI_CREDENTIAL_BLOB_SIZE] = {0};
    if (networks->count && !wifi_credentials_encode(legacy, sizeof legacy, &networks->items[0])) {
        clear(networks_blob, sizeof networks_blob);
        clear(legacy, sizeof legacy);
        wifi_networks_wipe(&merge_buffer);
        return 0;
    }
    nvs_handle_t handle;
    esp_err_t error = nvs_open("wifi", NVS_READWRITE, &handle);
    if (error == ESP_OK) {
        /* Preserve an old-only record in the list before replacing it. */
        if (prewrite) {
            error = nvs_set_blob(handle, "networks", networks_blob, sizeof networks_blob);
            if (error == ESP_OK) error = nvs_commit(handle);
        }
        if (error == ESP_OK && write_legacy) {
            error = networks->count ? nvs_set_blob(handle, "credentials", legacy, sizeof legacy) : nvs_erase_key(handle, "credentials");
            if (!networks->count && error == ESP_ERR_NVS_NOT_FOUND) error = ESP_OK;
        }
        if (error == ESP_OK && write_list) error = nvs_set_blob(handle, "networks", networks_blob, sizeof networks_blob);
        if (error == ESP_OK) error = nvs_commit(handle);
        nvs_close(handle);
    }
    clear(legacy, sizeof legacy);
    clear(networks_blob, sizeof networks_blob);
    if (error == ESP_OK && write_list && load_uncertain) {
        wifi_networks_wipe(&checkpoint);
        checkpoint = merge_buffer;
        strip_passwords(&checkpoint);
        if (write_legacy) wifi_networks_wipe(&pending_removed);
    }
    wifi_networks_wipe(&merge_buffer);
    return error != ESP_OK ? STORE_NOT_SAVED :
        !write_list ? STORE_SAVED_LATEST : !write_legacy ? STORE_SAVED_LIST : STORE_SAVED;
}

store_save_result store_save_networks(const wifi_networks *networks)
{
    store_save_result saved = save_networks(networks);
    if (saved != STORE_SAVED) ESP_LOGW("store", "Could not save complete network list");
    return saved;
}

int store_forget_network(const wifi_networks *current, const uint8_t *ssid, size_t len)
{
    static wifi_networks candidate;
    if (!current) return 0;
    /* Do not disturb the legacy record when the list cannot protect a rollback. */
    nvs_handle_t reader;
    esp_err_t read_error = nvs_open("wifi", NVS_READONLY, &reader);
    if (read_error == ESP_OK) {
        size_t length = sizeof networks_blob;
        read_error = nvs_get_blob(reader, "networks", networks_blob, &length);
        clear(networks_blob, sizeof networks_blob);
        nvs_close(reader);
    }
    if (!readable_or_damaged(read_error)) {
        ESP_LOGW("store", "Cannot forget while network list is unreadable");
        return 0;
    }
    candidate = *current;
    int removed = wifi_networks_remove(&candidate, ssid, len);
    store_save_result result = removed ? store_save_networks(&candidate) : STORE_NOT_SAVED;
    wifi_networks_wipe(&candidate);
    if (removed && result != STORE_SAVED) {
        store_save_result restored = store_save_networks(current);
        if (restored == STORE_NOT_SAVED)
            ESP_LOGW("store", "Could not restore retained credentials");
        else if (restored == STORE_SAVED_LIST)
            ESP_LOGW("store", "Restored list only; retained legacy record unreadable");
    }
    return removed && result == STORE_SAVED;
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
