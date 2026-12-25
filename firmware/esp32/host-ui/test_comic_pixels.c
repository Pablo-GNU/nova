#include "ui/comic_view.h"
#include "ui/settings_view.h"
#include "ui/wifi_view.h"
#include "ui/pair_view.h"

#include <inttypes.h>
#include <stdio.h>
#include <string.h>

static uint16_t pixels[320 * 480];
static const uint64_t expected[] = {
    UINT64_C(0xfd748c6733f3215b), /* voice-0-0-0 */
    UINT64_C(0xfd748c6733f3215b), /* voice-0-0-200 */
    UINT64_C(0xfd748c6733f3215b), /* voice-0-0-934 */
    UINT64_C(0x9b4628dbb436395e), /* voice-0-1-0 */
    UINT64_C(0x9b4628dbb436395e), /* voice-0-1-200 */
    UINT64_C(0x9b4628dbb436395e), /* voice-0-1-934 */
    UINT64_C(0x3a9ba1c5e8da667f), /* voice-0-2-0 */
    UINT64_C(0x3a9ba1c5e8da667f), /* voice-0-2-200 */
    UINT64_C(0x4aa3fde2f168e38c), /* voice-0-2-934 */
    UINT64_C(0xfe11f81e305670a1), /* voice-0-3-0 */
    UINT64_C(0xc523e3f63a51fc7b), /* voice-0-3-200 */
    UINT64_C(0xc523e3f63a51fc7b), /* voice-0-3-934 */
    UINT64_C(0xcd3e4590466213e7), /* voice-0-4-0 */
    UINT64_C(0xcd3e4590466213e7), /* voice-0-4-200 */
    UINT64_C(0xcd3e4590466213e7), /* voice-0-4-934 */
    UINT64_C(0x2c9dad4bbf393756), /* voice-0-5-0 */
    UINT64_C(0xbcb0dc2800b456cc), /* voice-0-5-200 */
    UINT64_C(0xbcb0dc2800b456cc), /* voice-0-5-934 */
    UINT64_C(0x01f19c364c333c2b), /* voice-0-6-0 */
    UINT64_C(0x01f19c364c333c2b), /* voice-0-6-200 */
    UINT64_C(0x01f19c364c333c2b), /* voice-0-6-934 */
    UINT64_C(0xecaf22db7aaf9e02), /* voice-0-7-0 */
    UINT64_C(0xecaf22db7aaf9e02), /* voice-0-7-200 */
    UINT64_C(0xecaf22db7aaf9e02), /* voice-0-7-934 */
    UINT64_C(0x63094dfd9ff50c7f), /* voice-0-8-0 */
    UINT64_C(0x63094dfd9ff50c7f), /* voice-0-8-200 */
    UINT64_C(0x63094dfd9ff50c7f), /* voice-0-8-934 */
    UINT64_C(0xb5975c5fd7f42b47), /* voice-0-9-0 */
    UINT64_C(0xb5975c5fd7f42b47), /* voice-0-9-200 */
    UINT64_C(0xb5975c5fd7f42b47), /* voice-0-9-934 */
    UINT64_C(0x2bbaccfc1224e2b9), /* night-hood-0 */
    UINT64_C(0x2bbaccfc1224e2b9), /* night-hood-200 */
    UINT64_C(0x2bbaccfc1224e2b9), /* night-hood-934 */
    UINT64_C(0x838fe978faf6d33f), /* voice-1-0-0 */
    UINT64_C(0x838fe978faf6d33f), /* voice-1-0-200 */
    UINT64_C(0x838fe978faf6d33f), /* voice-1-0-934 */
    UINT64_C(0x5c83e10fca8804cd), /* voice-1-1-0 */
    UINT64_C(0x5c83e10fca8804cd), /* voice-1-1-200 */
    UINT64_C(0x5c83e10fca8804cd), /* voice-1-1-934 */
    UINT64_C(0x28db792949f8a542), /* voice-1-2-0 */
    UINT64_C(0x28db792949f8a542), /* voice-1-2-200 */
    UINT64_C(0x4cb4723d0f301795), /* voice-1-2-934 */
    UINT64_C(0xc061ca1484a65330), /* voice-1-3-0 */
    UINT64_C(0x15666b8b34189fa1), /* voice-1-3-200 */
    UINT64_C(0x15666b8b34189fa1), /* voice-1-3-934 */
    UINT64_C(0x4fcea4631b468406), /* voice-1-4-0 */
    UINT64_C(0x4fcea4631b468406), /* voice-1-4-200 */
    UINT64_C(0x4fcea4631b468406), /* voice-1-4-934 */
    UINT64_C(0x2c1bccc8569e1fc2), /* voice-1-5-0 */
    UINT64_C(0x6a74d39aba47d17b), /* voice-1-5-200 */
    UINT64_C(0x6a74d39aba47d17b), /* voice-1-5-934 */
    UINT64_C(0x328498c100a5f429), /* voice-1-6-0 */
    UINT64_C(0x328498c100a5f429), /* voice-1-6-200 */
    UINT64_C(0x328498c100a5f429), /* voice-1-6-934 */
    UINT64_C(0xe2bb5f0eaa24bdc3), /* voice-1-7-0 */
    UINT64_C(0xe2bb5f0eaa24bdc3), /* voice-1-7-200 */
    UINT64_C(0xe2bb5f0eaa24bdc3), /* voice-1-7-934 */
    UINT64_C(0x873d18f4db170e6b), /* voice-1-8-0 */
    UINT64_C(0x873d18f4db170e6b), /* voice-1-8-200 */
    UINT64_C(0x873d18f4db170e6b), /* voice-1-8-934 */
    UINT64_C(0x997c61d07d061cd1), /* voice-1-9-0 */
    UINT64_C(0x997c61d07d061cd1), /* voice-1-9-200 */
    UINT64_C(0x997c61d07d061cd1), /* voice-1-9-934 */
    UINT64_C(0x2bbaccfc1224e2b9), /* night-gentle-0 */
    UINT64_C(0x2bbaccfc1224e2b9), /* night-gentle-200 */
    UINT64_C(0x2bbaccfc1224e2b9), /* night-gentle-934 */
    UINT64_C(0x0eb9aeb22c5d53cd), /* reply-1 */
    UINT64_C(0x0eb9aeb22c5d53cd), /* reply-2 */
    UINT64_C(0x240e55239d0c2c68), /* settings-0 */
    UINT64_C(0xa15415dc0e839d86), /* settings-1 */
    UINT64_C(0x1a7cf320f4e4da08), /* wifi-list */
    UINT64_C(0xcdd5a6e3fe6def6f), /* wifi-password */
    UINT64_C(0xee0167f31d945cac), /* pairing */
};

static uint64_t hash_canvas(void)
{
    uint64_t hash = UINT64_C(14695981039346656037);
    for (size_t i = 0; i < 320 * 480; i++) {
        hash = (hash ^ (pixels[i] & 255)) * UINT64_C(1099511628211);
        hash = (hash ^ (pixels[i] >> 8)) * UINT64_C(1099511628211);
    }
    return hash;
}

static int check(const char *name, size_t index, int print)
{
    uint64_t actual = hash_canvas();
    if (print) {
        printf("    UINT64_C(0x%016" PRIx64 "), /* %s */\n", actual, name);
        return 0;
    }
    if (index >= sizeof(expected) / sizeof(expected[0]) || actual != expected[index]) {
        fprintf(stderr, "%s: unexpected hash %016" PRIx64 "\n", name, actual);
        return 1;
    }
    return 0;
}

int main(int argc, char **argv)
{
    int print = argc == 2 && strcmp(argv[1], "--print") == 0;
    if (argc > 1 && !print) {
        return 2;
    }
    static const uint64_t times[] = {0, 200, 934};
    ui_canvas canvas;
    ui_canvas_init(&canvas, pixels);
    size_t index = 0;
    int failed = 0;
    char name[64];
    for (int avatar = 0; avatar < 2; avatar++) {
        for (int screen = COMIC_IDLE; screen <= COMIC_NIGHT; screen++) {
            for (size_t t = 0; t < sizeof(times) / sizeof(times[0]); t++) {
                comic_view view = {0};
                view.screen = (comic_screen)screen;
                view.gentleman = avatar;
                view.volume = 70;
                view.level = 3;
                comic_view_draw(&canvas, &view, times[t]);
                snprintf(name, sizeof(name), "voice-%d-%d-%" PRIu64, avatar, screen, times[t]);
                failed |= check(name, index++, print);
            }
        }
    }
    char reply[1001];
    memset(reply, 'a', 1000);
    reply[1000] = 0;
    for (int page = 0; page < 2; page++) {
        comic_view view = {0};
        view.screen = COMIC_SPEAKING;
        view.body = reply;
        view.first_line = page * 3;
        comic_view_draw(&canvas, &view, 0);
        snprintf(name, sizeof(name), "reply-%d", page + 1);
        failed |= check(name, index++, print);
    }
    for (int avatar = 0; avatar < 2; avatar++) {
        settings_view view = {.volume = 70, .muted = avatar, .network_name = "Casa",
                              .gentleman = avatar, .quiet_supported = 1};
        settings_view_draw(&canvas, &view);
        snprintf(name, sizeof(name), "settings-%d", avatar);
        failed |= check(name, index++, print);
    }
    wifi_setup wifi;
    wifi_setup_init(&wifi);
    wifi.screen = WIFI_LIST;
    wifi.count = 1;
    memcpy(wifi.aps[0].ssid, "Casa", 4);
    wifi.aps[0].ssid_len = 4;
    wifi.aps[0].rssi = -50;
    wifi.aps[0].security = WIFI_SECURED;
    wifi_view_draw_themed(&canvas, &wifi, 0, 0);
    failed |= check("wifi-list", index++, print);
    wifi.screen = WIFI_PASSWORD;
    memcpy(wifi.ssid, "Casa", 4);
    wifi.ssid_len = 4;
    wifi.secured = 1;
    wifi_view_draw_themed(&canvas, &wifi, 0, 0);
    failed |= check("wifi-password", index++, print);
    pair_view pair = {0};
    pair.screen = PAIR_READY;
    pair.name = "nova-esp-1234";
    pair.address = "192.168.50.20:7444";
    pair.fingerprint = "0123456789abcdef0123456789abcdef";
    pair_view_draw(&canvas, &pair);
    failed |= check("pairing", index++, print);
    if (!print && !failed) {
        puts("comic pixel hashes: PASS");
    }
    return failed;
}
