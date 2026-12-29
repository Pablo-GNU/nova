#include "identity_store.h"
#include "unlink.h"
#include "nvs.h"
#include "ui/record.h"
#include <assert.h>
#include <setjmp.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

/* The identity namespace has four keys in default NVS and one in trust NVS. */
static unsigned char blobs[5][128];
static size_t sizes[5];
static int fail_slot = -1, fail_read_slot = -1, fail_read_after = 0;
static int cut, commits, writes, staged = -1;
static unsigned char other[] = {11, 22, 33, 44}; /* wifi, audio, ui, microlink */
static jmp_buf reboot;
static int slot(int handle, const char *name)
{
    if (handle == 1) { assert(!strcmp(name, "trust")); return 3; }
    if (!strcmp(name, "key")) return 0;
    if (!strcmp(name, "bound")) return 1;
    if (!strcmp(name, "pending")) return 2;
    assert(!strcmp(name, "trust")); return 4;
}
void *host_heap_caps_malloc(size_t n) { return malloc(n); }
esp_err_t nvs_flash_init_partition(const char *p) { assert(!strcmp(p, "trust")); return ESP_OK; }
esp_err_t nvs_flash_erase_partition(const char *p) { (void)p; assert(0); return 1; }
esp_err_t nvs_open(const char *n, int mode, nvs_handle_t *h)
{
    (void)mode;
    if (!strcmp(n, "identity")) *h = 0;
    else if (!strcmp(n, "wifi")) *h = 2;
    else if (!strcmp(n, "audio")) *h = 3;
    else if (!strcmp(n, "ui")) *h = 4;
    else if (!strcmp(n, "microlink")) *h = 5;
    else return ESP_ERR_NVS_NOT_FOUND;
    return ESP_OK;
}
esp_err_t nvs_open_from_partition(const char *p, const char *n, int mode, nvs_handle_t *h)
{ assert(!strcmp(p, "trust") && !strcmp(n, "identity")); (void)mode; *h = 1; return ESP_OK; }
void nvs_close(nvs_handle_t h) { (void)h; }
esp_err_t nvs_get_stats(const char *p, nvs_stats_t *s)
{ (void)p; memset(s, 0, sizeof(*s)); s->available_entries = 10000; return ESP_OK; }
esp_err_t nvs_get_blob(nvs_handle_t h, const char *n, void *out, size_t *len)
{
    if (h >= 2 && h <= 5) {
        assert(!strcmp(n, "value"));
        if (out) { if (*len < 1) return ESP_ERR_NVS_INVALID_LENGTH; *(unsigned char *)out = other[h - 2]; }
        *len = 1; return ESP_OK;
    }
    int i = slot(h, n);
    if (i == fail_read_slot && commits >= fail_read_after) return 99;
    if (!sizes[i]) return ESP_ERR_NVS_NOT_FOUND;
    if (out) { if (*len < sizes[i]) return ESP_ERR_NVS_INVALID_LENGTH; memcpy(out, blobs[i], sizes[i]); }
    *len = sizes[i]; return ESP_OK;
}
esp_err_t nvs_set_blob(nvs_handle_t h, const char *n, const void *data, size_t len)
{
    int i = slot(h, n); assert(len <= sizeof blobs[i]);
    memcpy(blobs[i], data, len); sizes[i] = len; writes++; return ESP_OK;
}
esp_err_t nvs_erase_key(nvs_handle_t h, const char *n)
{
    int i = slot(h, n);
    if (i == fail_slot) return 99;
    if (!sizes[i]) return ESP_ERR_NVS_NOT_FOUND;
    staged = i; return ESP_OK;
}
esp_err_t nvs_commit(nvs_handle_t h)
{
    (void)h;
    if (staged >= 0) { sizes[staged] = 0; staged = -1; writes++; commits++; if (cut && commits == cut) longjmp(reboot, 1); }
    return ESP_OK;
}
static void setup(int full)
{
    memset(sizes, 0, sizeof sizes); fail_slot = fail_read_slot = -1;
    fail_read_after = cut = commits = writes = 0; staged = -1;
    identity_store_init();
    if (full) for (int i = 0; i < 5; i++) {
        unsigned type = i == 0 ? RECORD_KEY : RECORD_BOUND;
        unsigned char payload[] = { 7, 8, 9 };
        assert(record_encode(blobs[i], sizeof blobs[i], type, payload, sizeof payload));
        sizes[i] = sizeof payload + RECORD_HEADER_SIZE;
    }
}
static void intact_other(void)
{
    const char *names[] = {"wifi", "audio", "ui", "microlink"};
    const unsigned char expected[] = {11, 22, 33, 44};
    for (int i = 0; i < 4; i++) {
        nvs_handle_t h; unsigned char value = 0; size_t len = 1;
        assert(nvs_open(names[i], NVS_READONLY, &h) == ESP_OK);
        assert(nvs_get_blob(h, "value", &value, &len) == ESP_OK);
        assert(len == 1 && value == expected[i]); nvs_close(h);
    }
}
static void all_gone(void)
{ for (int i = 0; i < 5; i++) assert(!sizes[i]); intact_other(); }
int main(void)
{
    setup(1); assert(unlink_nova()); all_gone();
    fail_read_slot = 0; fail_read_after = commits;
    assert(unlink_nova_gone(1)); assert(unlink_nova_gone(0));
    fail_read_slot = -1; assert(unlink_nova_gone(0));
    setup(1); assert(!unlink_nova_gone(0));
    setup(0); identity_store_init(); all_gone();
    setup(0); assert(unlink_nova()); assert(writes == 0); all_gone();
    setup(1); sizes[3] = 0; assert(unlink_nova()); identity_store_init(); all_gone();
    setup(1); fail_read_slot = 0; fail_read_after = 1;
    assert(!unlink_nova()); assert(!sizes[0] && sizes[1] && sizes[2] && sizes[3] && sizes[4]);
    fail_read_slot = -1; assert(unlink_nova()); all_gone();
    setup(1); fail_slot = 0; assert(!unlink_nova());
    for (int i = 0; i < 5; i++) assert(sizes[i]);
    assert(writes == 0); fail_slot = -1; assert(unlink_nova()); all_gone();
    for (int i = 1; i < 5; i++) {
        setup(1); fail_slot = i; assert(!unlink_nova()); assert(!sizes[0]);
        fail_slot = -1; assert(unlink_nova()); all_gone();
    }
    for (int c = 1; c <= 5; c++) {
        setup(1); cut = c;
        if (!setjmp(reboot)) { (void)unlink_nova(); assert(!"cut not reached"); }
        cut = 0; assert(!sizes[0]); /* boot requires both key and bound */
        identity_store_init(); assert(unlink_leftovers()); all_gone();
    }
    puts("unlink: PASS"); return 0;
}
