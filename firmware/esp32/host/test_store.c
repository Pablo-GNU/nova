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
static int writes;
static int commits;
static int cut_after;
static int fail_open;
static int fail_open_read;
static int fail_read;
static int fail_list_read;
static int fail_legacy_read;

static record *lookup(const char *key)
{
    if (!strcmp(key, "credentials")) return &legacy_record;
    if (!strcmp(key, "networks")) return &list_record;
    assert(!"unexpected key");
    return NULL;
}

esp_err_t nvs_flash_init(void)
{
    return ESP_OK;
}
esp_err_t nvs_open(const char *name, int mode, nvs_handle_t *out)
{
    assert(!strcmp(name, "wifi"));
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
int nova_quiet_encode(const nova_quiet_config *c, uint8_t *b, size_t n)
{
    (void)c;
    (void)b;
    (void)n;
    return -1;
}
int nova_quiet_decode(nova_quiet_config *c, const uint8_t *b, size_t n)
{
    (void)c;
    (void)b;
    (void)n;
    return -1;
}

static void reset(void)
{
    memset(&legacy_record, 0, sizeof legacy_record);
    memset(&list_record, 0, sizeof list_record);
    writes = commits = cut_after = fail_open = fail_open_read = fail_read = fail_list_read = 0;
    fail_legacy_read = 0;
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
    assert(wifi_networks_encode(n, list_record.bytes, list_record.len));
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
    assert(writes == 3 && list_record.present && commits == 2);
    writes = commits = 0;
    assert(store_save_networks(&one));
    assert(writes == 0 && commits == 0);
    reset();
    raw_list(&one);
    assert_loaded(&one);
    assert(store_save_networks(&one));
    assert(writes == 2 && commits == 1);
    reset();
    raw_list(&one);
    raw_legacy(&a);
    assert_loaded(&one);
    raw_legacy(&b);
    assert_loaded(&two);
    assert(store_save_networks(&two));
    assert(writes == 3 && commits == 2);
    list_record.bytes[12] ^= 1;
    wifi_networks only_b = {0};
    assert(wifi_networks_add(&only_b, &b));
    assert_loaded(&only_b);
    writes = commits = 0;
    assert(store_save_networks(&only_b));
    assert(writes == 3 && commits == 2);
    assert_loaded(&only_b);
    writes = commits = 0;
    fail_read = 1;
    assert(store_save_networks(&two) == STORE_SAVED_LIST);
    assert(writes == 1 && commits == 1);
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
    assert(store_save_networks(&loaded));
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
        assert(!store_save_networks(&p.networks));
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
        assert(!store_save_networks(after));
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
    assert(store_save_networks(&reduced) == 2);
    /* The caller retains the original network; a later save cancels pending removal. */
    assert(store_save_networks(&loaded) == 2);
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
    assert(store_save_networks(&reduced) == 2);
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
    assert(store_save_networks(&loaded) == 3);
    fail_legacy_read = 0;
    assert(store_load_networks(&after));
    assert(after.count == 2 && after.items[0].ssid[0] == 'a');
    assert(wifi_networks_find(&after, (const uint8_t *)"b", 1));
    wifi_networks both = after;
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
    assert(!store_forget_network(&loaded, (const uint8_t *)"a", 1));
    fail_list_read = 1;
    assert(store_load_networks(&after));
    assert(wifi_networks_find(&after, (const uint8_t *)"a", 1));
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

int main(void)
{
    assert(store_init());
    test_legacy_first_power_cut();
    test_exhaustive_interrupted_saves();
    test_unknown_legacy_and_unreadable_list();
    test_unreadable_legacy_preserved();
    test_forget_restore();
    test_forget_save_results();
    test_load_and_migration();
    test_read_error_recovery();
    test_forget_cuts();
    test_power_cuts();
    puts("wifi store: PASS");
    return 0;
}
