#include "store.h"
#include <string.h>
#include "esp_log.h"
#include "esp_attr.h"
#include "nvs.h"
#include "nvs_flash.h"

typedef enum { RECORD_MISSING, RECORD_VALID, RECORD_ERROR } record_state;
typedef struct {
    record_state list, legacy;
    wifi_networks networks;
    uint32_t replaced;
    wifi_credentials old;
    uint32_t old_print;
} stored_state;

static int available, unreadable;
static EXT_RAM_BSS_ATTR stored_state stored;
/* A failed load can hide saved networks from the policy for the whole session.
 * Keep recovered extras until observed, forgotten, evicted, or the next load. */
static EXT_RAM_BSS_ATTR wifi_networks known, extras, effective_buffer, final_buffer, candidate;
static EXT_RAM_BSS_ATTR uint8_t list_blob[WIFI_NETWORKS_BLOB_SIZE];
static EXT_RAM_BSS_ATTR uint8_t legacy_blob[WIFI_CREDENTIAL_BLOB_SIZE];

static void clear(void *data, size_t size)
{
    volatile unsigned char *p = data;
    for (size_t i = 0; i < size; i++) p[i] = 0;
}

static int readable_or_damaged(esp_err_t error)
{
    return error == ESP_OK || error == ESP_ERR_NVS_NOT_FOUND ||
        error == ESP_ERR_NVS_INVALID_LENGTH || error == ESP_ERR_NVS_TYPE_MISMATCH;
}

static int same_credentials(const wifi_credentials *a, const wifi_credentials *b)
{
    return a->ssid_len == b->ssid_len && a->ssid_len &&
        !memcmp(a->ssid, b->ssid, a->ssid_len) &&
        !strncmp(a->password, b->password, sizeof a->password);
}

static void read_stored(stored_state *s)
{
    clear(s, sizeof *s);
    if (!available) {
        s->list = s->legacy = RECORD_ERROR;
        return;
    }
    nvs_handle_t handle;
    esp_err_t error = nvs_open("wifi", NVS_READONLY, &handle);
    if (error == ESP_ERR_NVS_NOT_FOUND) return;
    if (error != ESP_OK) {
        s->list = s->legacy = RECORD_ERROR;
        return;
    }
    size_t length = sizeof list_blob;
    error = nvs_get_blob(handle, "networks", list_blob, &length);
    if (!readable_or_damaged(error)) s->list = RECORD_ERROR;
    else if (error == ESP_OK &&
             wifi_networks_decode(&s->networks, &s->replaced, list_blob, length))
        s->list = RECORD_VALID;
    length = sizeof legacy_blob;
    error = nvs_get_blob(handle, "credentials", legacy_blob, &length);
    if (!readable_or_damaged(error)) s->legacy = RECORD_ERROR;
    else if (error == ESP_OK && wifi_credentials_decode(&s->old, legacy_blob, length)) {
        s->legacy = RECORD_VALID;
        s->old_print = wifi_networks_fingerprint(legacy_blob, length);
    }
    nvs_close(handle);
    clear(list_blob, sizeof list_blob);
    clear(legacy_blob, sizeof legacy_blob);
}

static void read_stored_retry(stored_state *s)
{
    for (int attempt = 0; attempt < 3; attempt++) {
        read_stored(s);
        if (s->list != RECORD_ERROR && s->legacy != RECORD_ERROR) break;
    }
}

static void effective(const stored_state *s, wifi_networks *out)
{
    wifi_networks_wipe(out);
    if (s->list == RECORD_VALID) *out = s->networks;
    if (s->legacy == RECORD_VALID &&
        (s->list != RECORD_VALID ||
         (s->old_print != s->replaced &&
          (!out->count || !same_credentials(&s->old, &out->items[0])))))
        (void)wifi_networks_merge(out, &s->old);
}

static void remember(const wifi_networks *n)
{
    for (size_t i = n->count; i > 0; i--) {
        wifi_credentials c = n->items[i - 1];
        clear(c.password, sizeof c.password);
        (void)wifi_networks_add(&known, &c);
        clear(&c, sizeof c);
    }
}

int store_init(void)
{
    esp_err_t error = nvs_flash_init();
    available = error == ESP_OK;
    if (!available) ESP_LOGW("store", "Credential storage unavailable");
    return available;
}

int store_load_networks(wifi_networks *out)
{
    if (!out) return 0;
    read_stored(&stored);
    effective(&stored, out);
    unreadable = stored.list == RECORD_ERROR || stored.legacy == RECORD_ERROR;
    wifi_networks_wipe(&known);
    wifi_networks_wipe(&extras);
    if (unreadable) remember(out);
    clear(&stored, sizeof stored);
    return out->count != 0;
}

static int write_legacy(const wifi_networks *n)
{
    nvs_handle_t handle;
    esp_err_t error = nvs_open("wifi", NVS_READWRITE, &handle);
    if (error != ESP_OK) return 0;
    if (n->count) {
        if (!wifi_credentials_encode(legacy_blob, sizeof legacy_blob, &n->items[0]))
            error = ESP_ERR_NVS_INVALID_LENGTH;
        else error = nvs_set_blob(handle, "credentials", legacy_blob, sizeof legacy_blob);
    } else {
        error = nvs_erase_key(handle, "credentials");
        if (error == ESP_ERR_NVS_NOT_FOUND) error = ESP_OK;
    }
    if (error == ESP_OK) error = nvs_commit(handle);
    nvs_close(handle);
    clear(legacy_blob, sizeof legacy_blob);
    return error == ESP_OK;
}

static int write_list(const wifi_networks *n, uint32_t old_print)
{
    if (!wifi_networks_encode(n, old_print, list_blob, sizeof list_blob)) return 0;
    nvs_handle_t handle;
    esp_err_t error = nvs_open("wifi", NVS_READWRITE, &handle);
    if (error == ESP_OK) {
        error = nvs_set_blob(handle, "networks", list_blob, sizeof list_blob);
        if (error == ESP_OK) error = nvs_commit(handle);
        nvs_close(handle);
    }
    clear(list_blob, sizeof list_blob);
    return error == ESP_OK;
}

static void make_final(const wifi_networks *n)
{
    if (unreadable) {
        effective(&stored, &effective_buffer);
        for (size_t i = effective_buffer.count; i > 0; i--) {
            const wifi_credentials *c = &effective_buffer.items[i - 1];
            if (!wifi_networks_find(n, c->ssid, c->ssid_len) &&
                !wifi_networks_find(&known, c->ssid, c->ssid_len))
                (void)wifi_networks_add(&extras, c);
        }
    }
    for (size_t i = 0; i < n->count; i++)
        (void)wifi_networks_remove(&extras, n->items[i].ssid, n->items[i].ssid_len);
    final_buffer = extras;
    for (size_t i = n->count; i > 0; i--)
        (void)wifi_networks_add(&final_buffer, &n->items[i - 1]);
    for (size_t i = extras.count; i > 0; i--) {
        wifi_credentials *c = &extras.items[i - 1];
        if (!wifi_networks_find(&final_buffer, c->ssid, c->ssid_len))
            (void)wifi_networks_remove(&extras, c->ssid, c->ssid_len);
    }
}

store_save_result store_save_networks(const wifi_networks *n)
{
    if (!n || n->count > WIFI_NETWORKS_LIMIT) return STORE_NOT_SAVED;
    read_stored_retry(&stored);
    store_save_result result = STORE_NOT_SAVED;
    if (stored.list != RECORD_ERROR && stored.legacy != RECORD_ERROR) {
        make_final(n);
        int list_equal = stored.list == RECORD_VALID &&
            wifi_networks_equal(&stored.networks, &final_buffer);
        int legacy_equal = final_buffer.count ?
            stored.legacy == RECORD_VALID && same_credentials(&stored.old, &final_buffer.items[0]) :
            stored.legacy == RECORD_MISSING;
        if (unreadable) {
            if (write_list(&final_buffer, stored.old_print)) {
                if (!write_legacy(&final_buffer))
                    ESP_LOGW("store", "Could not update legacy credentials");
                result = STORE_SAVED;
            }
        } else if (list_equal && legacy_equal) {
            result = STORE_SAVED;
        } else if (list_equal && stored.replaced == stored.old_print) {
            if (write_legacy(&final_buffer)) result = STORE_SAVED;
        } else if (write_list(&final_buffer, stored.old_print)) {
            if (!write_legacy(&final_buffer))
                ESP_LOGW("store", "Could not update legacy credentials");
            result = STORE_SAVED;
        }
        if (result == STORE_SAVED) {
            if (unreadable) remember(&final_buffer);
            unreadable = 0;
        }
    }
    if (unreadable) remember(n);
    clear(&stored, sizeof stored);
    wifi_networks_wipe(&effective_buffer);
    wifi_networks_wipe(&final_buffer);
    clear(list_blob, sizeof list_blob);
    clear(legacy_blob, sizeof legacy_blob);
    if (result != STORE_SAVED) ESP_LOGW("store", "Could not save complete network list");
    return result;
}

int store_forget_network(const wifi_networks *current, const uint8_t *ssid, size_t len)
{
    if (!current) return 0;
    read_stored_retry(&stored);
    int safe = stored.list != RECORD_ERROR && stored.legacy != RECORD_ERROR;
    clear(&stored, sizeof stored);
    if (!safe) return 0;
    candidate = *current;
    int removed = wifi_networks_remove(&candidate, ssid, len);
    store_save_result result = removed ? store_save_networks(&candidate) : STORE_NOT_SAVED;
    wifi_networks_wipe(&candidate);
    return removed && result == STORE_SAVED;
}

int store_load_volume(unsigned *volume, unsigned *restore)
{
    if (!available || !volume || !restore) return 0;
    nvs_handle_t handle;
    if (nvs_open("audio", NVS_READONLY, &handle) != ESP_OK) return 0;
    uint8_t value = 0, saved_restore = 0;
    esp_err_t error = nvs_get_u8(handle, "volume", &value);
    esp_err_t restore_error = nvs_get_u8(handle, "vol_restore", &saved_restore);
    nvs_close(handle);
    if (error != ESP_OK || (restore_error != ESP_OK && restore_error != ESP_ERR_NVS_NOT_FOUND)) return 0;
    *volume = value;
    *restore = saved_restore;
    return 1;
}

int store_save_volume(unsigned volume, unsigned restore)
{
    if (!available || volume > 100 || restore > 100) return 0;
    nvs_handle_t handle;
    if (nvs_open("audio", NVS_READWRITE, &handle) != ESP_OK) return 0;
    esp_err_t error = nvs_set_u8(handle, "volume", (uint8_t)volume);
    if (error == ESP_OK) error = nvs_set_u8(handle, "vol_restore", (uint8_t)restore);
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

int store_load_zone(char out[NOVA_ZONE_RULE_MAX + 1])
{
    char rule[NOVA_ZONE_RULE_MAX + 1];
    if (!available || !out) return 0;
    nvs_handle_t handle;
    if (nvs_open("ui", NVS_READONLY, &handle) != ESP_OK) return 0;
    size_t length = sizeof rule;
    esp_err_t error = nvs_get_blob(handle, "zone", rule, &length);
    nvs_close(handle);
    if (error != ESP_OK || !length || length > sizeof rule ||
        rule[length - 1] != '\0' || strlen(rule) != length - 1 || !nova_zone_valid(rule)) return 0;
    memcpy(out, rule, length);
    return 1;
}

int store_save_zone(const char *rule)
{
    if (!available || !nova_zone_valid(rule)) return 0;
    nvs_handle_t handle;
    if (nvs_open("ui", NVS_READWRITE, &handle) != ESP_OK) return 0;
    esp_err_t error = nvs_set_blob(handle, "zone", rule, strlen(rule) + 1);
    if (error == ESP_OK) error = nvs_commit(handle);
    nvs_close(handle);
    return error == ESP_OK;
}

int store_load_quiet(nova_quiet_config *config)
{
    static EXT_RAM_BSS_ATTR uint8_t blob[NOVA_QUIET_ENCODED_MAX];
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
    static EXT_RAM_BSS_ATTR uint8_t blob[NOVA_QUIET_ENCODED_MAX];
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
