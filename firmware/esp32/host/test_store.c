#include "store.h"
#include "ui/net_policy.h"
#include "nvs.h"
#include <assert.h>
#include <stdio.h>
#include <string.h>

typedef struct {
    uint8_t bytes[WIFI_NETWORKS_BLOB_SIZE];
    size_t len;
    int present;
} record;

static record legacy_record;
static record list_record;
static record zone_record;
static int writes;
static int commits;
static int cut_after;
static int fail_open;
static int fail_open_read;
static int fail_read;
static int fail_list_read;
static int fail_legacy_read;
static int fail_list_remaining, fail_legacy_remaining, fail_legacy_write;

static record *lookup(const char *key)
{
    if (!strcmp(key, "credentials")) return &legacy_record;
    if (!strcmp(key, "networks")) return &list_record;
    if (!strcmp(key, "zone")) return &zone_record;
    assert(!"unexpected key");
    return NULL;
}

esp_err_t nvs_flash_init(void)
{
    return ESP_OK;
}
esp_err_t nvs_open(const char *name, int mode, nvs_handle_t *out)
{
    assert(!strcmp(name, "wifi") || !strcmp(name, "ui"));
    if (fail_open || (fail_open_read && mode == NVS_READONLY)) return 99;
    *out = 1;
    return ESP_OK;
}
void nvs_close(nvs_handle_t handle)
{
    assert(handle == 1);
}
esp_err_t nvs_get_blob(nvs_handle_t handle, const char *key, void *out, size_t *len)
{
    assert(handle == 1);
    if (!strcmp(key, "networks") && fail_list_remaining > 0) { fail_list_remaining--; return 99; }
    if (!strcmp(key, "credentials") && fail_legacy_remaining > 0) { fail_legacy_remaining--; return 99; }
    if (fail_read || (fail_list_read && !strcmp(key, "networks")) ||
        (fail_legacy_read && !strcmp(key, "credentials"))) return 99;
    record *r = lookup(key);
    if (!r->present || *len < r->len) return ESP_ERR_NVS_NOT_FOUND;
    memcpy(out, r->bytes, r->len);
    *len = r->len;
    return ESP_OK;
}
esp_err_t nvs_set_blob(nvs_handle_t handle, const char *key, const void *data, size_t len)
{
    assert(handle == 1);
    if (fail_legacy_write && !strcmp(key, "credentials")) return 99;
    record *r = lookup(key);
    assert(len <= sizeof r->bytes);
    memcpy(r->bytes, data, len);
    r->len = len;
    r->present = 1;
    writes++;
    return writes == cut_after ? 99 : ESP_OK;
}
esp_err_t nvs_erase_key(nvs_handle_t handle, const char *key)
{
    assert(handle == 1);
    record *r = lookup(key);
    if (!r->present) return ESP_ERR_NVS_NOT_FOUND;
    r->present = 0;
    writes++;
    return writes == cut_after ? 99 : ESP_OK;
}
esp_err_t nvs_commit(nvs_handle_t handle)
{
    assert(handle == 1);
    commits++;
    return ESP_OK;
}
esp_err_t nvs_get_u8(nvs_handle_t h, const char *k, uint8_t *v)
{
    (void)h;
    (void)k;
    (void)v;
    return ESP_ERR_NVS_NOT_FOUND;
}
esp_err_t nvs_set_u8(nvs_handle_t h, const char *k, uint8_t v)
{
    (void)h;
    (void)k;
    (void)v;
    return 99;
}
static void reset(void)
{
    memset(&legacy_record, 0, sizeof legacy_record);
    memset(&list_record, 0, sizeof list_record);
    memset(&zone_record, 0, sizeof zone_record);
    writes = commits = cut_after = fail_open = fail_open_read = fail_read = fail_list_read = 0;
    fail_legacy_read = 0;
    fail_list_remaining = fail_legacy_remaining = fail_legacy_write = 0;
}
static void test_zone_store(void)
{
    char out[NOVA_ZONE_RULE_MAX + 1];
    reset();
    assert(!store_load_zone(out));
    assert(store_save_zone("CST6"));
    assert(store_load_zone(out) && !strcmp(out, "CST6"));
    memcpy(zone_record.bytes, "bad", 4);
    zone_record.len = 4;
    assert(!store_load_zone(out));
    assert(!store_save_zone("bad"));
}
static wifi_credentials credential(char name, const char *password)
{
    wifi_credentials c = {0};
    c.ssid[0] = (uint8_t)name;
    c.ssid_len = 1;
    strcpy(c.password, password);
    return c;
}
static void raw_legacy(const wifi_credentials *c)
{
    legacy_record.len = WIFI_CREDENTIAL_BLOB_SIZE;
    legacy_record.present = 1;
    assert(wifi_credentials_encode(legacy_record.bytes, legacy_record.len, c));
}
static void raw_list(const wifi_networks *n)
{
    list_record.len = WIFI_NETWORKS_BLOB_SIZE;
    list_record.present = 1;
    assert(wifi_networks_encode(n, 0, list_record.bytes, list_record.len));
}
static void assert_loaded(const wifi_networks *expected)
{
    wifi_networks loaded = {0};
    assert(store_load_networks(&loaded) == (expected->count != 0));
    assert(wifi_networks_equal(&loaded, expected));
    wifi_networks_wipe(&loaded);
}
static void test_load_and_migration(void)
{
    wifi_credentials a = credential('a', "old");
    wifi_credentials b = credential('b', "new");
    wifi_networks empty = {0};
    wifi_networks one = {0};
    wifi_networks two = {0};
    assert(wifi_networks_add(&one, &a));
    two = one;
    assert(wifi_networks_add(&two, &b));
    reset();
    assert_loaded(&empty);
    raw_legacy(&a);
    assert_loaded(&one);
    assert(store_save_networks(&one));
    assert(writes == 2 && list_record.present && commits == 2);
    writes = commits = 0;
    assert(store_save_networks(&one));
    assert(writes == 0 && commits == 0);
    reset();
    raw_list(&one);
    assert_loaded(&one);
    assert(store_save_networks(&one));
    assert(writes == 1 && commits == 1);
    reset();
    raw_list(&one);
    raw_legacy(&a);
    assert_loaded(&one);
    raw_legacy(&b);
    assert_loaded(&two);
    assert(store_save_networks(&two));
    assert(writes == 2 && commits == 2);
    list_record.bytes[12] ^= 1;
    wifi_networks only_b = {0};
    assert(wifi_networks_add(&only_b, &b));
    assert_loaded(&only_b);
    writes = commits = 0;
    assert(store_save_networks(&only_b));
    assert(writes == 2 && commits == 2);
    assert_loaded(&only_b);
    writes = commits = 0;
    fail_read = 1;
    assert(store_save_networks(&two) == STORE_NOT_SAVED);
    assert(writes == 0 && commits == 0);
    fail_read = 0;
    fail_open = 1;
    writes = commits = 0;
    assert(!store_save_networks(&two));
    assert(writes == 0 && commits == 0);
}
static void test_read_error_recovery(void)
{
    reset();
    wifi_credentials a = credential('a', "a");
    wifi_credentials b = credential('b', "b");
    wifi_credentials c = credential('c', "c");
    wifi_networks original = {0};
    assert(wifi_networks_add(&original, &c));
    assert(wifi_networks_add(&original, &a));
    raw_list(&original);
    raw_legacy(&a);
    fail_list_read = 1;
    wifi_networks loaded = {0};
    assert(store_load_networks(&loaded));
    assert(loaded.count == 1);
    assert(wifi_networks_add(&loaded, &b));
    assert(store_save_networks(&loaded) == STORE_NOT_SAVED);
    assert(writes == 0);
    fail_list_read = 0;
    wifi_networks expected = original;
    assert_loaded(&expected);
    wifi_networks_wipe(&loaded);
    wifi_networks_wipe(&expected);
    reset();
    raw_list(&original);
    raw_legacy(&a);
    fail_list_read = 1;
    assert(store_load_networks(&loaded));
    assert(wifi_networks_add(&loaded, &b));
    fail_list_read = 0;
    assert(store_save_networks(&loaded));
    assert(wifi_networks_remove(&loaded, (const uint8_t *)"b", 1));
    fail_list_read = 1;
    assert(store_save_networks(&loaded) == STORE_NOT_SAVED);
    fail_list_read = 0;
    assert(store_save_networks(&loaded));
    assert_loaded(&original);
    wifi_networks_wipe(&loaded);
    reset();
    raw_list(&original);
    raw_legacy(&a);
    fail_open_read = 1;
    assert(!store_load_networks(&loaded));
    assert(wifi_networks_add(&loaded, &b));
    fail_open_read = 0;
    assert(store_save_networks(&loaded));
    expected = original;
    assert(wifi_networks_add(&expected, &b));
    assert_loaded(&expected);
    wifi_networks_wipe(&loaded);
    wifi_networks_wipe(&expected);
    reset();
    raw_legacy(&a);
    fail_open_read = 1;
    assert(!store_load_networks(&loaded));
    assert(wifi_networks_add(&loaded, &b));
    fail_open_read = 0;
    assert(store_save_networks(&loaded));
    wifi_networks migrated = {0};
    assert(wifi_networks_add(&migrated, &a));
    assert(wifi_networks_add(&migrated, &b));
    assert_loaded(&migrated);
    wifi_networks_wipe(&migrated);
    wifi_networks_wipe(&loaded);
    reset();
    raw_list(&original);
    raw_legacy(&a);
    fail_list_read = 1;
    assert(store_load_networks(&loaded));
    net_policy p;
    net_policy_init(&p, &loaded);
    assert(net_policy_forget(&p, (const uint8_t *)"a", 1));
    assert(wifi_networks_add(&p.networks, &b));
    fail_list_read = 0;
    assert(store_save_networks(&p.networks));
    wifi_networks wanted = {0};
    assert(wifi_networks_add(&wanted, &c));
    assert(wifi_networks_add(&wanted, &b));
    assert_loaded(&wanted);
    net_policy_wipe(&p);
    wifi_networks_wipe(&wanted);
    wifi_networks_wipe(&loaded);
    wifi_networks_wipe(&original);
}

static void test_forget_cuts(void)
{
    wifi_credentials a = credential('a', "a");
    wifi_credentials b = credential('b', "b");
    wifi_networks original = {0};
    assert(wifi_networks_add(&original, &a));
    assert(wifi_networks_add(&original, &b));
    for (int cut = 1; cut <= 2; cut++) {
        reset();
        raw_list(&original);
        raw_legacy(&b);
        wifi_networks loaded = {0};
        assert(store_load_networks(&loaded));
        net_policy p;
        net_policy_init(&p, &loaded);
        assert(net_policy_forget(&p, (const uint8_t *)"a", 1));
        cut_after = cut;
        assert(store_save_networks(&p.networks) == (cut == 1 ? STORE_NOT_SAVED : STORE_SAVED));
        cut_after = 0;
        wifi_networks after = {0};
        assert(store_load_networks(&after));
        assert(wifi_networks_find(&after, (const uint8_t *)"b", 1));
        net_policy_wipe(&p);
        wifi_networks_wipe(&loaded);
        wifi_networks_wipe(&after);
    }
    reset();
    raw_list(&original);
    raw_legacy(&b);
    wifi_networks loaded = {0};
    assert(store_load_networks(&loaded));
    net_policy p;
    net_policy_init(&p, &loaded);
    assert(net_policy_forget(&p, (const uint8_t *)"a", 1));
    assert(net_policy_forget(&p, (const uint8_t *)"b", 1));
    assert(store_save_networks(&p.networks));
    assert_loaded(&p.networks);
    net_policy_wipe(&p);
    wifi_networks_wipe(&loaded);
    wifi_networks_wipe(&original);
}

static void power_cut(const wifi_networks *before, const wifi_networks *after)
{
    for (int cut = 1; cut <= 2; cut++) {
        reset();
        raw_list(before);
        raw_legacy(&before->items[0]);
        cut_after = cut;
        assert(store_save_networks(after) == (cut == 1 ? STORE_NOT_SAVED : STORE_SAVED));
        assert(writes == cut);
        cut_after = 0;
        assert_loaded(after);
    }
}
static void test_power_cuts(void)
{
    wifi_credentials a = credential('a', "old");
    wifi_credentials b = credential('b', "new");
    wifi_networks before = {0};
    assert(wifi_networks_add(&before, &a));
    wifi_networks after = before;
    assert(wifi_networks_add(&after, &b));
    power_cut(&before, &after);
    a = credential('a', "replacement");
    after = before;
    assert(wifi_networks_add(&after, &a));
    power_cut(&before, &after);
    before.count = 0;
    for (char name = 'a'; name <= 'h'; name++) {
        wifi_credentials c = credential(name, "secret");
        assert(wifi_networks_add(&before, &c));
    }
    after = before;
    wifi_credentials ninth = credential('i', "secret");
    assert(wifi_networks_add(&after, &ninth));
    power_cut(&before, &after);
    assert(!wifi_networks_find(&after, (const uint8_t *)"a", 1));
}
static void test_forget_save_results(void)
{
    wifi_credentials a = credential('a', "secret-a");
    wifi_credentials b = credential('b', "secret-b");
    wifi_networks original = {0}, loaded = {0}, reduced, after = {0};
    assert(wifi_networks_add(&original, &b));
    assert(wifi_networks_add(&original, &a));
    reset(); raw_list(&original); raw_legacy(&a);
    assert(store_load_networks(&loaded));
    reduced = loaded;
    assert(wifi_networks_remove(&reduced, (const uint8_t *)"a", 1));
    assert(store_save_networks(&reduced) == 1);
    assert_loaded(&reduced);

    reset(); raw_list(&original); raw_legacy(&a);
    fail_list_read = 1;
    assert(store_load_networks(&loaded));
    reduced = loaded;
    assert(wifi_networks_remove(&reduced, (const uint8_t *)"a", 1));
    assert(store_save_networks(&reduced) == STORE_NOT_SAVED);
    /* The unreadable list prevents forgetting the legacy network. */
    assert(store_save_networks(&loaded) == STORE_NOT_SAVED);
    fail_list_read = 0;
    assert(store_save_networks(&loaded) == 1);
    assert(store_load_networks(&after));
    assert(wifi_networks_find(&after, (const uint8_t *)"a", 1));
    assert(wifi_networks_find(&after, (const uint8_t *)"b", 1));
    reduced = after;
    assert(wifi_networks_remove(&reduced, (const uint8_t *)"a", 1));
    assert(store_save_networks(&reduced) == 1);
    assert_loaded(&reduced);

    reset(); raw_list(&original); raw_legacy(&a);
    fail_list_read = 1;
    assert(store_load_networks(&loaded));
    reduced = loaded;
    assert(wifi_networks_remove(&reduced, (const uint8_t *)"a", 1));
    assert(store_save_networks(&reduced) == STORE_NOT_SAVED);
    fail_list_read = 0;
    assert(store_load_networks(&after));
    assert(wifi_networks_find(&after, (const uint8_t *)"a", 1));
    assert(wifi_networks_find(&after, (const uint8_t *)"b", 1));
    reduced = after;
    assert(wifi_networks_remove(&reduced, (const uint8_t *)"a", 1));
    fail_open = 1;
    assert(store_save_networks(&reduced) == 0);
    fail_open = 0;
    assert(store_load_networks(&after));
    assert(wifi_networks_find(&after, (const uint8_t *)"a", 1));
    wifi_networks_wipe(&original); wifi_networks_wipe(&loaded);
    wifi_networks_wipe(&reduced); wifi_networks_wipe(&after);
}

static void test_unreadable_legacy_preserved(void)
{
    reset();
    wifi_credentials a = credential('a', "old"), b = credential('b', "new");
    wifi_networks loaded = {0}, after = {0};
    raw_legacy(&a);
    fail_legacy_read = 1;
    assert(!store_load_networks(&loaded));
    assert(wifi_networks_add(&loaded, &b));
    assert(store_save_networks(&loaded) == STORE_NOT_SAVED);
    fail_legacy_read = 0;
    assert(store_load_networks(&after));
    assert(after.count == 1 && after.items[0].ssid[0] == 'a');
    wifi_networks both = after;
    assert(wifi_networks_add(&both, &b));
    reset(); raw_list(&both); raw_legacy(&a);
    fail_legacy_read = 1;
    assert(store_load_networks(&loaded));
    assert(!store_forget_network(&loaded, (const uint8_t *)"a", 1));
    fail_legacy_read = 0;
    assert(store_load_networks(&after));
    assert(wifi_networks_find(&after, (const uint8_t *)"a", 1));
    assert(wifi_networks_find(&after, (const uint8_t *)"b", 1));
    wifi_networks_wipe(&both);
    wifi_networks_wipe(&loaded); wifi_networks_wipe(&after);
}

static void test_forget_restore(void)
{
    wifi_credentials a = credential('a', "old"), b = credential('b', "next");
    wifi_networks all = {0}, loaded = {0}, after = {0};
    assert(wifi_networks_add(&all, &b));
    assert(wifi_networks_add(&all, &a));
    for (int extra = 0; extra < 2; extra++) {
        reset(); raw_list(&all); raw_legacy(&a);
        fail_list_read = 1;
        assert(store_load_networks(&loaded));
        if (extra) assert(wifi_networks_add(&loaded, &b));
        if (extra) assert(wifi_networks_add(&loaded, &a));
        assert(!store_forget_network(&loaded, (const uint8_t *)"a", 1));
        assert(store_load_networks(&after));
        assert(wifi_networks_find(&after, (const uint8_t *)"a", 1));
    }
    reset(); raw_list(&all); raw_legacy(&a);
    assert(store_load_networks(&loaded));
    cut_after = writes + 2;
    assert(store_forget_network(&loaded, (const uint8_t *)"a", 1));
    assert(store_load_networks(&after));
    assert(!wifi_networks_find(&after, (const uint8_t *)"a", 1));
    assert(wifi_networks_find(&after, (const uint8_t *)"b", 1));
    wifi_networks_wipe(&all); wifi_networks_wipe(&loaded); wifi_networks_wipe(&after);
}

static void test_legacy_first_power_cut(void)
{
    wifi_credentials a = credential('a', "old"), b = credential('b', "new");
    wifi_networks loaded = {0}, after = {0};
    reset(); raw_legacy(&a);
    assert(store_load_networks(&loaded));
    assert(wifi_networks_add(&loaded, &b));
    cut_after = 1;
    assert(store_save_networks(&loaded) == STORE_NOT_SAVED);
    cut_after = 0;
    assert(store_load_networks(&after));
    assert(wifi_networks_find(&after, (const uint8_t *)"a", 1));
    assert(wifi_networks_find(&after, (const uint8_t *)"b", 1));
    wifi_networks_wipe(&loaded); wifi_networks_wipe(&after);
}

static void test_unknown_legacy_and_unreadable_list(void)
{
    wifi_credentials a = credential('a', "old"), b = credential('b', "new");
    wifi_networks loaded = {0}, after = {0};
    reset(); raw_legacy(&a);
    fail_legacy_read = 1;
    assert(!store_load_networks(&loaded));
    fail_legacy_read = 0;
    fail_list_read = 1;
    assert(wifi_networks_add(&loaded, &b));
    assert(store_save_networks(&loaded) == STORE_NOT_SAVED);
    fail_list_read = 0;
    assert(store_load_networks(&after));
    assert(wifi_networks_find(&after, (const uint8_t *)"a", 1));
    wifi_networks_wipe(&loaded); wifi_networks_wipe(&after);
}

static void test_exhaustive_interrupted_saves(void)
{
    wifi_credentials a = credential('a', "a");
    for (int pattern = 0; pattern < 81; pattern++) {
        reset(); raw_legacy(&a);
        wifi_networks current = {0};
        assert(store_load_networks(&current));
        int choices = pattern;
        for (char name = 'b'; name <= 'e'; name++) {
            wifi_credentials next = credential(name, "new");
            assert(wifi_networks_add(&current, &next));
            int cut = choices % 3 + 1;
            choices /= 3;
            cut_after = writes + cut;
            (void)store_save_networks(&current);
            cut_after = 0;
            assert(store_load_networks(&current));
            for (char expected = 'a'; expected <= name; expected++)
                assert(wifi_networks_find(&current, (const uint8_t *)&expected, 1));
        }
        wifi_networks_wipe(&current);
    }
    reset(); raw_legacy(&a);
    wifi_networks previous = {0};
    assert(wifi_networks_add(&previous, &a));
    raw_list(&previous);
    wifi_networks current = {0};
    assert(store_load_networks(&current));
    wifi_credentials replacement = credential('a', "replacement");
    assert(wifi_networks_add(&current, &replacement));
    cut_after = writes + 1;
    assert(store_save_networks(&current) == STORE_NOT_SAVED);
    cut_after = 0;
    assert(store_load_networks(&current));
    assert(!strcmp(current.items[0].password, "replacement"));
    wifi_networks_wipe(&current); wifi_networks_wipe(&previous);
}

static void test_consecutive_cuts_order(void)
{
    reset();
    wifi_networks current = {0}, after = {0};
    for (char c = 'a'; c <= 'h'; c++) {
        wifi_credentials v = credential(c, "pw");
        assert(wifi_networks_add(&current, &v));
    }
    raw_list(&current); raw_legacy(&current.items[0]);
    assert(store_load_networks(&current));
    wifi_credentials a = credential('a', "pw");
    assert(wifi_networks_add(&current, &a));
    cut_after = writes + 1;
    (void)store_save_networks(&current);
    cut_after = 0;
    assert(store_load_networks(&after));
    assert(wifi_networks_equal(&current, &after));
    wifi_credentials i = credential('i', "pw");
    assert(wifi_networks_add(&after, &i));
    cut_after = writes + 1;
    (void)store_save_networks(&after);
    cut_after = 0;
    assert(store_load_networks(&current));
    assert(wifi_networks_equal(&current, &after));
    wifi_networks_wipe(&current); wifi_networks_wipe(&after);
}

static void test_transient_read_no_repeated_writes(void)
{
    reset();
    wifi_networks original = {0}, loaded = {0};
    wifi_credentials a = credential('a', "a"), b = credential('b', "b");
    assert(wifi_networks_add(&original, &a));
    assert(wifi_networks_add(&original, &b));
    raw_list(&original); raw_legacy(&b);
    fail_list_read = 1;
    assert(store_load_networks(&loaded));
    fail_list_read = 0;
    for (int i = 0; i < 100; i++) assert(store_save_networks(&loaded));
    assert(writes == 2);
    assert(store_load_networks(&loaded));
    assert(wifi_networks_equal(&loaded, &original));
    wifi_networks_wipe(&original); wifi_networks_wipe(&loaded);
}

static void test_recovered_extras_lifecycle(void)
{
    reset();
    wifi_credentials a = credential('a', "a"), b = credential('b', "b");
    wifi_credentials c = credential('c', "c");
    wifi_networks original = {0}, session = {0}, reboot = {0};
    assert(wifi_networks_add(&original, &c));
    assert(wifi_networks_add(&original, &a));
    raw_list(&original); raw_legacy(&a);
    fail_list_read = 1;
    assert(store_load_networks(&session));
    fail_list_read = 0;
    assert(wifi_networks_add(&session, &b));
    assert(store_save_networks(&session) == STORE_SAVED);
    assert(wifi_networks_add(&session, &c));
    assert(store_save_networks(&session) == STORE_SAVED);
    assert(store_forget_network(&session, (const uint8_t *)"c", 1));
    assert(wifi_networks_remove(&session, (const uint8_t *)"c", 1));
    assert(store_save_networks(&session) == STORE_SAVED);
    assert(store_load_networks(&reboot));
    assert(!wifi_networks_find(&reboot, (const uint8_t *)"c", 1));
    reset(); raw_list(&original); raw_legacy(&a);
    fail_list_read = 1;
    assert(store_load_networks(&session));
    fail_list_read = 0;
    assert(store_save_networks(&session) == STORE_SAVED);
    for (char name = 'd'; name <= 'j'; name++) {
        wifi_credentials next = credential(name, "x");
        assert(wifi_networks_add(&session, &next));
    }
    assert(session.count == 8);
    assert(store_save_networks(&session) == STORE_SAVED);
    assert(wifi_networks_remove(&session, (const uint8_t *)"j", 1));
    assert(store_save_networks(&session) == STORE_SAVED);
    assert(store_load_networks(&reboot));
    assert(!wifi_networks_find(&reboot, (const uint8_t *)"c", 1));
    wifi_networks_wipe(&original); wifi_networks_wipe(&session); wifi_networks_wipe(&reboot);
}

static void test_downgrade_and_repair(void)
{
    reset();
    wifi_credentials a = credential('a', "a"), b = credential('b', "b");
    wifi_networks original = {0}, loaded = {0};
    assert(wifi_networks_add(&original, &a));
    assert(wifi_networks_add(&original, &b));
    raw_list(&original);
    raw_legacy(&b);
    assert(store_load_networks(&loaded));
    assert(wifi_networks_equal(&loaded, &original));
    for (int i = 0; i < 100; i++) assert(store_save_networks(&loaded) == STORE_SAVED);
    assert(writes == 0);
    raw_legacy(&a);
    assert(store_load_networks(&loaded));
    assert(loaded.items[0].ssid[0] == 'a' && loaded.items[1].ssid[0] == 'b');
    reset();
    raw_list(&original); raw_legacy(&a);
    list_record.bytes[0] = 1;
    list_record.len -= 4;
    uint32_t sum = wifi_networks_fingerprint(list_record.bytes, list_record.len - 4);
    for (unsigned i = 0; i < 4; i++) list_record.bytes[list_record.len - 4 + i] = (uint8_t)(sum >> (8 * i));
    assert(store_load_networks(&loaded));
    assert(loaded.count == 1 && loaded.items[0].ssid[0] == 'a');
    reset();
    raw_list(&original); raw_legacy(&b);
    assert(store_load_networks(&loaded));
    assert(wifi_networks_add(&loaded, &a));
    cut_after = writes + 1;
    assert(store_save_networks(&loaded) == STORE_NOT_SAVED);
    cut_after = 0;
    assert(store_load_networks(&original));
    assert(wifi_networks_equal(&original, &loaded));
    int previous = writes;
    assert(store_save_networks(&loaded) == STORE_SAVED);
    assert(writes == previous + 1);
    previous = writes;
    assert(store_save_networks(&loaded) == STORE_SAVED);
    assert(writes == previous);
    wifi_networks_wipe(&original); wifi_networks_wipe(&loaded);
}

typedef struct {
    char name[8];
    char password[8];
    size_t count;
} reference;

static void ref_add(reference *r, char name, char password)
{
    size_t pos = 0;
    while (pos < r->count && r->name[pos] != name) pos++;
    if (pos == r->count && r->count < 8) r->count++;
    if (pos >= r->count) pos = r->count - 1;
    for (size_t i = pos; i > 0; i--) {
        r->name[i] = r->name[i - 1];
        r->password[i] = r->password[i - 1];
    }
    r->name[0] = name;
    r->password[0] = password;
}

static void ref_remove(reference *r, char name)
{
    size_t i = 0;
    while (i < r->count && r->name[i] != name) i++;
    if (i == r->count) return;
    for (; i + 1 < r->count; i++) {
        r->name[i] = r->name[i + 1];
        r->password[i] = r->password[i + 1];
    }
    r->count--;
}

static void ref_networks(const reference *r, wifi_networks *out)
{
    wifi_networks_wipe(out);
    for (size_t i = r->count; i > 0; i--) {
        char password[2] = {r->password[i - 1], 0};
        wifi_credentials c = credential(r->name[i - 1], password);
        assert(wifi_networks_add(out, &c));
    }
}

static void ref_check(const reference *r, const wifi_networks *actual)
{
    assert(actual->count == r->count);
    for (size_t i = 0; i < r->count; i++) {
        assert(actual->items[i].ssid_len == 1 && actual->items[i].ssid[0] == r->name[i]);
        assert(actual->items[i].password[0] == r->password[i] && !actual->items[i].password[1]);
    }
}

static void model_step(reference *r, unsigned op, unsigned step, unsigned cut, unsigned fault)
{
    wifi_networks current = {0}, desired = {0}, loaded = {0};
    ref_networks(r, &current);
    reference next = *r;
    char forgotten = r->count ? r->name[r->count - 1] : 0;
    char name = (char)('a' + step % 12);
    if (op == 0 || !next.count) ref_add(&next, name, 'p');
    else if (op == 1) ref_add(&next, next.name[next.count - 1], next.password[next.count - 1]);
    else if (op == 2) ref_add(&next, next.name[0], next.password[0] == 'p' ? 'q' : 'p');
    else ref_remove(&next, next.name[next.count - 1]);
    ref_networks(&next, &desired);
    cut_after = cut ? writes + (int)cut : 0;
    fail_list_remaining = fault == 1;
    fail_legacy_remaining = fault == 2;
    if (op == 3 && forgotten)
        (void)store_forget_network(&current, (const uint8_t *)&forgotten, 1);
    else
        (void)store_save_networks(&desired);
    cut_after = 0;
    fail_list_remaining = fail_legacy_remaining = 0;
    (void)store_load_networks(&loaded);
    ref_check(&next, &loaded);
    *r = next;
    wifi_networks_wipe(&current);
    wifi_networks_wipe(&desired);
    wifi_networks_wipe(&loaded);
}

static void model_seed(reference *r, int full)
{
    reset();
    memset(r, 0, sizeof *r);
    for (int i = 0; i < (full ? 8 : 2); i++) ref_add(r, (char)('a' + i), 'p');
    wifi_networks initial = {0}, loaded = {0};
    ref_networks(r, &initial);
    raw_list(&initial);
    raw_legacy(&initial.items[0]);
    assert(store_load_networks(&loaded));
    ref_check(r, &loaded);
    wifi_networks_wipe(&initial);
    wifi_networks_wipe(&loaded);
}

static void test_reference_model(void)
{
    for (int full = 0; full < 2; full++) {
        for (unsigned operations = 0; operations < 1024; operations++) {
            /* A cut after the second write and no cut leave identical records.
             * Cover all 2^5 durable states, plus an uncut run for each sequence. */
            for (unsigned cuts = 0; cuts <= 32; cuts++) {
                reference r;
                model_seed(&r, full);
                unsigned a = operations;
                for (unsigned step = 0; step < 5; step++) {
                    unsigned cut = cuts == 32 ? 0 : 1 + ((cuts >> step) & 1);
                    model_step(&r, a % 4, step + 8, cut, (operations + cuts + step) % 3);
                    a /= 4;
                }
            }
        }
    }
    reference r;
    model_seed(&r, 1);
    unsigned seed = 0x8173u;
    for (unsigned i = 0; i < 30000; i++) {
        seed = seed * 1664525u + 1013904223u;
        unsigned op = (seed >> 8) % 4;
        seed = seed * 1664525u + 1013904223u;
        model_step(&r, op, seed >> 8, seed % 3, (seed >> 12) % 3);
    }
}

static void test_transient_save_list(void)
{
    reset();
    wifi_credentials a = credential('a', "a"), b = credential('b', "b");
    wifi_networks session = {0}, after = {0};
    raw_legacy(&a);
    assert(store_load_networks(&session));
    assert(wifi_networks_add(&session, &b));
    fail_list_remaining = 1;
    (void)store_save_networks(&session);
    assert(store_load_networks(&after));
    assert(wifi_networks_find(&after, (const uint8_t *)"a", 1));
    wifi_networks_wipe(&session); wifi_networks_wipe(&after);
}

static void test_transient_save_legacy(void)
{
    reset();
    wifi_networks session = {0}, expected = {0}, after = {0};
    for (char c = 'a'; c <= 'h'; c++) {
        wifi_credentials v = credential(c, "p");
        assert(wifi_networks_add(&session, &v));
    }
    raw_list(&session); raw_legacy(&session.items[0]);
    assert(store_load_networks(&session));
    fail_legacy_write = 1;
    assert(store_forget_network(&session, (const uint8_t *)"h", 1));
    fail_legacy_write = 0;
    assert(store_load_networks(&session));
    expected = session;
    wifi_credentials i = credential('i', "p");
    assert(wifi_networks_add(&expected, &i));
    fail_legacy_remaining = 1;
    store_save_result result = store_save_networks(&expected);
    assert(store_load_networks(&after));
    assert(wifi_networks_equal(&after, result == STORE_SAVED ? &expected : &session));
    wifi_networks_wipe(&session); wifi_networks_wipe(&expected); wifi_networks_wipe(&after);
}

static void test_read_retry_limit(void)
{
    wifi_credentials a = credential('a', "a"), b = credential('b', "b");
    for (int legacy = 0; legacy < 2; legacy++) {
        for (int failures = 1; failures <= 3; failures++) {
            reset();
            wifi_networks session = {0}, after = {0};
            assert(wifi_networks_add(&session, &a));
            raw_list(&session); raw_legacy(&a);
            assert(store_load_networks(&session));
            assert(wifi_networks_add(&session, &b));
            if (legacy) fail_legacy_remaining = failures;
            else fail_list_remaining = failures;
            store_save_result result = store_save_networks(&session);
            assert(result == (failures < 3 ? STORE_SAVED : STORE_NOT_SAVED));
            assert((failures < 3 && writes == 2) || (failures == 3 && writes == 0));
            assert(store_load_networks(&after));
            assert(wifi_networks_find(&after, (const uint8_t *)"a", 1));
            assert(!!wifi_networks_find(&after, (const uint8_t *)"b", 1) == (failures < 3));
            wifi_networks_wipe(&session); wifi_networks_wipe(&after);
        }
        reset();
        wifi_networks session = {0};
        assert(wifi_networks_add(&session, &a));
        raw_list(&session); raw_legacy(&a);
        assert(store_load_networks(&session));
        if (legacy) fail_legacy_remaining = 3;
        else fail_list_remaining = 3;
        assert(!store_forget_network(&session, (const uint8_t *)"a", 1));
        assert(writes == 0);
        wifi_networks_wipe(&session);
    }
}

int main(void)
{
    assert(store_init());
    test_read_retry_limit();
    test_transient_save_legacy();
    test_transient_save_list();
    test_recovered_extras_lifecycle();
    test_downgrade_and_repair();
    test_reference_model();
    test_transient_read_no_repeated_writes();
    test_consecutive_cuts_order();
    test_legacy_first_power_cut();
    test_exhaustive_interrupted_saves();
    test_unknown_legacy_and_unreadable_list();
    test_unreadable_legacy_preserved();
    test_forget_restore();
    test_forget_save_results();
    test_zone_store();
    test_load_and_migration();
    test_read_error_recovery();
    test_forget_cuts();
    test_power_cuts();
    puts("wifi store: PASS");
    return 0;
}
