#include <stdlib.h>
#include <string.h>
#include "driver/gpio.h"
#include "esp_check.h"
#include "esp_attr.h"
#include "esp_heap_caps.h"
#include "esp_system.h"
#include "esp_timer.h"
#include "freertos/FreeRTOS.h"
#include "freertos/task.h"
#include "audio.h"
#include "audio_test.h"
#include "clock.h"
#include "identity_store.h"
#include "link_reset.h"
#include "nova_service.h"
#include "power_board.h"
#include "nova/identity.h"
#include "panel.h"
#include "pair_alloc.h"
#include "pair_service.h"
#include "store.h"
#include "tailscale.h"
#include "touch.h"
#include "wifi.h"
#include "ui/boot_button.h"
#include "ui/volume_mute.h"
#include "ui/bound_record.h"
#include "ui/comic_status.h"
#include "ui/comic_draw.h"
#include "ui/speech_scroll.h"
#include "ui/idle_view.h"
#include "ui/links_view.h"
#include "ui/record.h"
#include "ui/voice_view.h"
#include "ui/voice_status.h"
#include "ui/net_policy.h"
#include "ui/pair_view.h"
#include "ui/screen_policy.h"
#include "ui/screen_power.h"
#include "ui/settings_view.h"
#include "ui/wifi_setup.h"
#include "ui/wifi_view.h"

static const char *TAG = "terminal";
static int boot_available;
static int service_started;
static int boot_muted;

typedef enum { PRESS_NONE, PRESS_WIFI } pressed_button;
typedef struct {
    wifi_setup setup;
    net_policy policy;
    screen_policy screen;
    pair_event pairing;
    uint32_t scan_request;
    uint64_t network_started_ms;
    uint64_t network_save_at;
    int network_save_pending;
    int setup_visible;
    pressed_button pressed;
    screen_choice pressed_screen;
    pair_touch pair_touch_state;
    voice_touch voice_touch_state;
    volume_state volume;
    uint64_t volume_changed_ms;
    int volume_dirty;
    int muted;
    uint64_t mute_notice_until;
    int bound;
    int test_hidden;
    boot_button boot;
    int test_waiting;
    int test_owns_pause;
    uint64_t test_wait_at;
    audio_test_state test_state;
    nova_service_info voice_info;
    voice_status voice_status;
    int voice_seen;
    uint64_t notice_at;
    int notice_hidden;
    int gentleman;
    int settings_visible;
    links_view links;
    int links_visible;
    int nova_unlinked;
    int reset_running;
    int pairing_stopped;
    uint32_t network_ip;
    uint64_t links_since;
    uint64_t restart_at;
    settings_hit settings_pressed;
    uint64_t settings_activity;
    char network_name[33];
    tailscale_status tailscale;
    char reply[NOVA_SERVICE_TEXT_SIZE];
    char transcript[NOVA_SERVICE_TEXT_SIZE];
    char clock_text[6];
    char date_text[64];
    int clock_valid;
    speech_scroll scroll;
    uint32_t scroll_reply;
    int first_line;
    int scroll_dirty;
    uint64_t line_offsets[128];
    size_t line_count;
    uint64_t reply_chars;
    uint64_t page_at;
    uint64_t last_activity;
    comic_hit comic_pressed;
    int consume_touch;
    int quiet;
    screen_power power;
} app_state;

static void wipe(void *data, size_t size)
{
    volatile unsigned char *p = data;
    for (size_t i = 0; i < size; i++) p[i] = 0;
}

static void links_data(app_state *app)
{
    app->links.nova_linked = app->bound && !app->nova_unlinked;
    app->links.tailscale = app->tailscale.state;
    app->links.tailscale_ip = app->tailscale.ip;
    app->links.login_url = app->tailscale.login_url;
    app->links.tailscale_identity = tailscale_linked();
}

static void close_links(app_state *app)
{
    if (!app->reset_running && (app->nova_unlinked || tailscale_needs_restart())) esp_restart();
    app->links_visible = 0;
    wipe(app->tailscale.login_url, sizeof app->tailscale.login_url);
    links_data(app);
    links_update(&app->links);
}

static void set_network(app_state *app, int up, uint32_t ip, uint64_t now)
{
    app->network_ip = up ? ip : 0;
    if (up) tailscale_network_up();
    else tailscale_network_down();
    uint32_t generation = pair_service_network(up && !app->pairing_stopped && !app->nova_unlinked, ip);
    if (service_started) {
        nova_service_network(up && !app->reset_running && !app->nova_unlinked);
    }
    screen_policy_network(&app->screen, up, generation);
    if (up) app->network_started_ms = now;
    else memset(&app->pairing, 0, sizeof app->pairing);
}

static void run_policy(app_state *app)
{
    uint32_t generation = 0;
    net_action action = net_policy_next(&app->policy, &generation);
    if (action == NET_ACTION_SCAN) wifi_driver_scan(generation);
    else if (action == NET_ACTION_CONNECT) {
        const wifi_credentials *c = app->policy.setup_attempt ? &app->policy.pending : &app->policy.saved;
        if (!app->policy.setup_attempt) {
            memcpy(app->network_name, c->ssid, c->ssid_len);
            app->network_name[c->ssid_len] = 0;
            if (app->setup_visible && app->setup.screen == WIFI_CONNECTING) {
                app->setup.ssid_len = c->ssid_len;
                memcpy(app->setup.ssid, c->ssid, c->ssid_len);
            }
        }
        wifi_driver_connect(c, generation, app->policy.setup_attempt);
    }
}

static void open_setup(app_state *app, uint64_t now);

static void refresh_saved(app_state *app)
{
    wifi_saved saved[WIFI_SAVED_LIMIT] = {0};
    size_t count = net_policy_ssid_count(&app->policy);
    if (count > WIFI_SAVED_LIMIT) count = WIFI_SAVED_LIMIT;
    size_t n = 0;
    for (size_t i = 0; i < count; i++) {
        size_t len = 0;
        if (net_policy_ssid_at(&app->policy, i, saved[n].ssid, &len)) {
            saved[n].ssid_len = (uint8_t)len;
            saved[n].secured = (uint8_t)net_policy_saved_secured(&app->policy, i);
            n++;
        }
    }
    wifi_setup_set_saved(&app->setup, saved, n);
    wifi_setup_set_allow_close(&app->setup, app->policy.setup_online || app->policy.has_saved);
}

static void dispatch(app_state *app, wifi_action *action, uint64_t now)
{
    if (action->kind == WIFI_ACT_SCAN) {
        app->scan_request = (app->scan_request + 1) & ~NET_SCAN_AUTO;
        if (!app->scan_request) app->scan_request++;
        wifi_driver_scan(app->scan_request);
    } else if (action->kind == WIFI_ACT_CONNECT) {
        wifi_credentials credentials = {0};
        credentials.ssid_len = action->ssid_len;
        memcpy(credentials.ssid, action->ssid, action->ssid_len);
        memcpy(credentials.password, action->password, sizeof credentials.password);
        uint32_t generation = net_policy_connect(&app->policy, &credentials);
        if (generation) {
            set_network(app, 0, 0, now);
            run_policy(app);
        } else {
            app->setup.screen = WIFI_LIST;
            refresh_saved(app);
        }
        wipe(&credentials, sizeof credentials);
    } else if (action->kind == WIFI_ACT_CONNECT_SAVED) {
        uint32_t generation = net_policy_connect_saved(&app->policy, action->ssid, action->ssid_len);
        if (generation) {
            set_network(app, 0, 0, now);
            run_policy(app);
        } else {
            app->setup.screen = WIFI_LIST;
            refresh_saved(app);
        }
    } else if (action->kind == WIFI_ACT_FORGET) {
        if (store_forget_network(&app->policy.networks, action->ssid, action->ssid_len) &&
            net_policy_forget(&app->policy, action->ssid, action->ssid_len)) {
            app->network_save_pending = 0;
            refresh_saved(app);
        } else {
            wifi_setup_forget_failed(&app->setup);
        }
    } else if (action->kind == WIFI_ACT_OPEN_SETUP) {
        open_setup(app, now);
    } else if (action->kind == WIFI_ACT_CLOSE) {
        app->setup_visible = 0;
        app->test_hidden = 0;
        if (app->policy.state == NET_SETUP) {
            (void)net_policy_close(&app->policy);
            run_policy(app);
            if (app->policy.state == NET_SETUP) app->setup_visible = 1;
        }
        wifi_setup_wipe(&app->setup);
    }
    wipe(action, sizeof *action);
}

static void open_setup(app_state *app, uint64_t now)
{
    if (service_started && app->voice_info.voice_state == NOVA_VOICE_LISTENING) {
        nova_service_press();
    }
    if (app->policy.state == NET_CONNECTING || app->policy.state == NET_SCANNING) wifi_driver_stop();
    net_policy_open_setup(&app->policy);
    wifi_setup_init(&app->setup);
    app->setup_visible = 1;
    wifi_action action = wifi_setup_start_allow_close(&app->setup,
        app->policy.setup_online || app->policy.has_saved);
    refresh_saved(app);
    dispatch(app, &action, now);
}

static void network_event(app_state *app, const net_event *event, uint64_t now)
{
    if (event->kind == NET_EVENT_SCAN) {
        static EXT_RAM_BSS_ATTR wifi_ap aps[40];
        if (event->generation & NET_SCAN_AUTO) {
            if (app->policy.state == NET_SCANNING &&
                event->generation == (app->policy.generation | NET_SCAN_AUTO)) {
                size_t count = wifi_driver_scan_copy(aps, 40);
                (void)net_policy_scan_result(&app->policy, event->generation, aps, count, now);
            }
        } else if (app->setup_visible && event->generation == app->scan_request) {
            size_t count = wifi_driver_scan_copy(aps, 40);
            wifi_setup_scan_result(&app->setup, aps, count);
        }
    } else if (event->kind == NET_EVENT_CONNECTED) {
        int setup_attempt = app->policy.setup_attempt;
        if (net_policy_success(&app->policy, event->generation, now)) {
            set_network(app, 1, event->ipv4, now);
            app->network_save_pending =
                store_save_networks(&app->policy.networks) == STORE_NOT_SAVED;
            app->network_save_at = now;
            tailscale_log(app->network_save_pending ? "wifi_save_failed" : "wifi_saved");
            memcpy(app->network_name, app->policy.saved.ssid, app->policy.saved.ssid_len);
            app->network_name[app->policy.saved.ssid_len] = 0;
            if (setup_attempt) {
                if (app->setup_visible) refresh_saved(app);
                wifi_setup_connected(&app->setup);
            } else {
                app->setup_visible = 0;
            }
        }
    } else if (event->kind == NET_EVENT_FAILED) {
        int setup_attempt = app->policy.setup_attempt;
        if (net_policy_failure(&app->policy, event->generation, now)) {
            set_network(app, 0, 0, now);
            if (setup_attempt) wifi_setup_failed(&app->setup, event->error);
            else if (app->policy.state != NET_SETUP) app->setup_visible = 0;
            if (app->setup_visible && app->policy.state == NET_SETUP) refresh_saved(app);
        }
    }
    run_policy(app);
}

static pair_screen pair_screen_for(pair_event_state state)
{
    switch (state) {
    case PAIR_EVENT_READY: return PAIR_READY;
    case PAIR_EVENT_ACTIVE: return PAIR_ACTIVE;
    case PAIR_EVENT_BOUND: return PAIR_BOUND;
    case PAIR_EVENT_ERROR: return PAIR_ERROR;
    default: return PAIR_PREPARING;
    }
}

static void pairing_event(app_state *app, const pair_event *event, uint64_t now)
{
    pair_screen state = pair_screen_for(event->state);
    if (screen_policy_event(&app->screen, state, event->paired_in_boot,
                            event->generation, now)) {
        app->pairing = *event;
        if (event->state == PAIR_EVENT_BOUND && !app->bound) {
            app->bound = 1;
            if (service_started) {
                nova_service_bound(1);
            }
        }
    }
}

static void handle_pair_button(app_state *app, pair_button button, uint64_t now)
{
    if (button == PAIR_BUTTON_WIFI) open_setup(app, now);
    else if (button == PAIR_BUTTON_RETRY) {
        pair_service_retry();
        screen_policy_event(&app->screen, PAIR_PREPARING, 0, app->screen.generation, now);
    } else if (button == PAIR_BUTTON_ACCEPT) screen_policy_dismiss(&app->screen);
}

static int test_visible(const app_state *app)
{
    return app->test_state != AUDIO_TEST_IDLE && !app->test_hidden;
}

static int voice_visible(const app_state *app, screen_choice screen)
{
    int preparing = screen == SCREEN_PAIR &&
                    screen_policy_pair_screen(&app->screen) == PAIR_PREPARING;
    return voice_view_visible(app->bound, screen == SCREEN_IDLE, preparing, test_visible(app));
}

static voice_screen current_voice_screen(const app_state *app)
{
    if (test_visible(app)) {
        switch (app->test_state) {
        case AUDIO_TEST_LISTENING: return VOICE_LISTENING;
        case AUDIO_TEST_SPEAKING: return VOICE_SPEAKING;
        case AUDIO_TEST_ERROR: return VOICE_ERROR;
        default: break;
        }
    }
    return app->voice_status.screen;
}

static void handle_voice_button(app_state *app, voice_button button, uint64_t now)
{
    if (button == VOICE_BUTTON_WIFI) {
        if (app->test_state != AUDIO_TEST_IDLE) app->test_hidden = 1;
        open_setup(app, now);
    } else if (button == VOICE_BUTTON_MINUS) {
        unsigned previous = app->volume.volume;
        volume_mute_set(&app->volume, app->volume.volume >= 10 ? app->volume.volume - 10 : 0);
        audio_set_volume(app->volume.volume);
        if (previous != app->volume.volume) {
            app->volume_changed_ms = now;
            app->volume_dirty = 1;
        }
    } else if (button == VOICE_BUTTON_PLUS) {
        unsigned previous = app->volume.volume;
        volume_mute_set(&app->volume, app->volume.volume <= 90 ? app->volume.volume + 10 : 100);
        audio_set_volume(app->volume.volume);
        if (previous != app->volume.volume) {
            app->volume_changed_ms = now;
            app->volume_dirty = 1;
        }
    } else if (button == VOICE_BUTTON_MUTE) {
        app->muted = !app->muted;
        nova_service_mute(app->muted);
        if (app->muted && app->test_state != AUDIO_TEST_IDLE) {
            audio_test_cancel();
        }
        if (!store_save_muted(app->muted)) {
            ESP_LOGW(TAG, "Could not persist mute");
        }
    } else if (button == VOICE_BUTTON_ACTION) {
        if (test_visible(app)) {
            audio_test_cancel();
        } else if (service_started && app->voice_status.accepts_press &&
                   (!app->muted || app->voice_info.voice_state != NOVA_VOICE_IDLE)) {
            nova_service_press();
        }
    }
}

static comic_view current_comic_view(const app_state *app, uint64_t now)
{
    comic_status_input in = {0};
    in.link = app->voice_info.link_state;
    in.voice = app->voice_info.voice_state;
    in.follow_up = app->voice_info.follow_up;
    in.muted = app->muted;
    in.clock_valid = app->clock_valid;
    in.hour = app->clock_valid ? (app->clock_text[0] - '0') * 10 +
        app->clock_text[1] - '0' : 0;
    in.idle_ms = now - app->last_activity;
    in.has_reply = app->reply[0] != 0;
    if (app->voice_status.screen == VOICE_ERROR) {
        in.error_text = app->voice_status.text;
    } else if (app->voice_status.screen == VOICE_IDLE && !app->muted) {
        in.notice_text = app->voice_status.text;
    }
    comic_status status = comic_status_map(&in);
    comic_view view = {0};
    view.screen = status.screen;
    view.gentleman = app->gentleman;
    view.muted = app->muted;
    view.body = status.body;
    view.time = app->clock_valid ? app->clock_text : NULL;
    view.date = status.screen == COMIC_IDLE && status.body ? status.body :
        (app->clock_valid ? app->date_text : NULL);
    view.volume = app->volume.volume;
    view.level = (app->voice_info.level * 3 + 99) / 100;
    view.first_line = app->first_line;
    view.pressed = app->comic_pressed == COMIC_HIT_ACTION;
    view.away = app->voice_info.link_state == NOVA_LINK_CONNECTED && tailscale_using_tunnel();
    if (status.screen == COMIC_SPEAKING) {
        view.body = app->reply[0] ? app->reply : "";
    } else if (status.screen == COMIC_LISTENING || status.screen == COMIC_FOLLOW_UP) {
        view.body = app->transcript[0] ? app->transcript : NULL;
    }
    return view;
}

static void handle_comic_button(app_state *app, comic_hit hit, uint64_t now)
{
    comic_view view = current_comic_view(app, now);
    if (hit == COMIC_HIT_SETTINGS) {
        app->settings_visible = 1;
        app->settings_activity = now;
    } else if (hit == COMIC_HIT_ACTION && view.screen == COMIC_OFFLINE) {
        open_setup(app, now);
    } else if (hit == COMIC_HIT_MUTE ||
               (hit == COMIC_HIT_ACTION && view.screen == COMIC_MUTED)) {
        handle_voice_button(app, VOICE_BUTTON_MUTE, now);
    } else if (hit == COMIC_HIT_ACTION) {
        handle_voice_button(app, VOICE_BUTTON_ACTION, now);
    } else if (hit == COMIC_HIT_SILENCE) {
        volume_mute_toggle(&app->volume);
        audio_set_volume(app->volume.volume);
        app->volume_changed_ms = now;
        app->volume_dirty = 1;
    } else if (hit == COMIC_HIT_VOLUME) {
        volume_mute_set(&app->volume, app->volume.volume >= 100 ? 10 : ((app->volume.volume / 10) + 1) * 10);
        audio_set_volume(app->volume.volume);
        app->volume_changed_ms = now;
        app->volume_dirty = 1;
    }
}

static void handle_touch(app_state *app, wifi_touch_phase phase, int x, int y, uint64_t now)
{
    screen_choice screen = screen_policy_choose(&app->screen, app->setup_visible, now);
    if (app->links_visible) {
        app->settings_activity = now;
        if (phase == WIFI_DOWN || phase == WIFI_UP) {
            links_data(app);
            links_screen previous = app->links.screen;
            links_action action = links_touch(&app->links, phase == WIFI_DOWN, x, y);
            if (previous == LINKS_FAILED && app->links.screen == LINKS_HOME && app->nova_unlinked)
                esp_restart();
            if (previous != LINKS_QR && app->links.screen == LINKS_QR) app->links_since = now;
            if (action.kind == LINKS_ACT_CLOSE) {
                close_links(app);
            } else if (action.kind == LINKS_ACT_RESET) {
                if (service_started) nova_service_network(0);
                if (action.targets & LINKS_TARGET_NOVA) {
                    app->pairing_stopped = 1;
                    (void)pair_service_network(0, 0);
                }
                app->reset_running = 1;
                if (!link_reset_start(action.targets)) {
                    app->reset_running = 0;
                    links_result(&app->links, 0);
                    if (app->nova_unlinked) app->restart_at = now + 20000;
                    if (app->nova_unlinked) {
                        app->pairing_stopped = 1;
                    } else if (app->pairing_stopped && app->screen.network) {
                        app->pairing_stopped = 0;
                        set_network(app, 1, app->network_ip, now);
                    } else {
                        app->pairing_stopped = 0;
                        if (service_started && app->screen.network && !app->nova_unlinked)
                            nova_service_network(1);
                    }
                }
            }
        }
    } else if (app->settings_visible) {
        app->settings_activity = now;
        if (phase == WIFI_DOWN) {
            app->settings_pressed = settings_view_hit(x, y);
        } else if (phase == WIFI_UP) {
            settings_hit hit = settings_view_hit(x, y);
            if (hit != app->settings_pressed) {
                hit = SETTINGS_HIT_NONE;
            }
            app->settings_pressed = SETTINGS_HIT_NONE;
            if (hit == SETTINGS_HIT_BACK) {
                app->settings_visible = 0;
            } else if (hit == SETTINGS_HIT_VOLUME_DOWN) {
                handle_voice_button(app, VOICE_BUTTON_MINUS, now);
            } else if (hit == SETTINGS_HIT_VOLUME_UP) {
                handle_voice_button(app, VOICE_BUTTON_PLUS, now);
            } else if (hit == SETTINGS_HIT_MUTE) {
                handle_voice_button(app, VOICE_BUTTON_MUTE, now);
            } else if (hit == SETTINGS_HIT_WIFI) {
                app->settings_visible = 0;
                open_setup(app, now);
            } else if (hit == SETTINGS_HIT_LINKS) {
                links_open(&app->links);
                links_data(app);
                app->links_visible = 1;
            } else if (hit == SETTINGS_HIT_AVATAR) {
                if (service_started) {
                    nova_service_set_style(!app->gentleman);
                } else {
                    app->voice_info.style_failed = 1;
                }
            } else if (hit == SETTINGS_HIT_QUIET) {
                if (service_started) {
                    nova_service_set_quiet(!app->voice_info.quiet);
                } else {
                    app->voice_info.quiet_failed = 1;
                }
            }
        }
    } else if (voice_visible(app, screen)) {
        if (test_visible(app)) {
            voice_screen voice = current_voice_screen(app);
            if (phase == WIFI_DOWN) {
                voice_touch_down(&app->voice_touch_state, voice, x, y);
            } else if (phase == WIFI_UP) {
                voice_button button = voice_touch_up(&app->voice_touch_state, voice, x, y);
                handle_voice_button(app, button, now);
            }
        } else if (phase == WIFI_DOWN) {
            comic_view view = current_comic_view(app, now);
            app->last_activity = now;
            app->comic_pressed = comic_view_hit(&view, x, y);
        } else if (phase == WIFI_UP) {
            comic_view view = current_comic_view(app, now);
            comic_hit hit = comic_view_hit(&view, x, y);
            if (hit == app->comic_pressed) {
                handle_comic_button(app, hit, now);
            }
            app->comic_pressed = COMIC_HIT_NONE;
        }
    } else if (screen == SCREEN_WIFI) {
        if (phase == WIFI_DOWN) {
            app->last_activity = now;
        }
        wifi_action action;
        wifi_setup_touch(&app->setup, phase, x, y, &action);
        dispatch(app, &action, now);
    } else if (phase == WIFI_DOWN) {
        app->last_activity = now;
        app->pressed_screen = screen;
        app->pressed = screen == SCREEN_IDLE && idle_view_hit(x, y) ? PRESS_WIFI : PRESS_NONE;
        if (screen == SCREEN_PAIR) {
            pair_touch_down(&app->pair_touch_state, screen_policy_pair_screen(&app->screen), x, y);
        }
    } else if (phase == WIFI_UP) {
        if (screen == app->pressed_screen && screen == SCREEN_IDLE &&
            app->pressed == PRESS_WIFI && idle_view_hit(x, y)) {
            open_setup(app, now);
        } else if (screen == app->pressed_screen && screen == SCREEN_PAIR) {
            pair_button button = pair_touch_up(&app->pair_touch_state,
                                                screen_policy_pair_screen(&app->screen), x, y);
            handle_pair_button(app, button, now);
        }
        app->pressed = PRESS_NONE;
        app->pair_touch_state.down = 0;
    }
}

static pair_view_error view_error(pair_event_error error)
{
    if (error == PAIR_ERROR_STORAGE) return PAIR_VIEW_STORAGE;
    if (error == PAIR_ERROR_NETWORK) return PAIR_VIEW_NETWORK;
    return PAIR_VIEW_RESOURCE;
}

static void draw_screen(ui_canvas *canvas, app_state *app, uint64_t now, unsigned tick)
{
    screen_choice screen = screen_policy_choose(&app->screen, app->setup_visible, now);
    if (app->links_visible) {
        links_data(app);
        links_view_draw(canvas, &app->links, app->gentleman);
    } else if (app->settings_visible) {
        settings_view view = {0};
        view.volume = app->volume.volume;
        view.muted = app->muted;
        view.network_name = app->network_name;
        view.gentleman = app->gentleman;
        view.style_failed = app->voice_info.style_failed;
        view.quiet = app->voice_info.quiet;
        view.quiet_supported = app->voice_info.quiet_supported;
        view.quiet_failed = app->voice_info.quiet_failed;
        view.pressed = app->settings_pressed;
        view.tailscale = app->tailscale.state;
        view.tailscale_ip = app->tailscale.ip;
        view.tailscale_name = app->tailscale.name;
        settings_view_draw(canvas, &view);
    } else if (voice_visible(app, screen) && !test_visible(app)) {
        comic_view view = current_comic_view(app, now);
        comic_view_draw(canvas, &view, now - app->page_at);
    } else if (voice_visible(app, screen)) {
        voice_view view = {0};
        view.screen = current_voice_screen(app);
        view.level = audio_level();
        view.volume = app->volume.volume;
        view.muted = app->muted;
        view.follow_up = app->voice_info.follow_up;
        if (test_visible(app)) {
            view.excerpt = "Reproduciendo la grabación de prueba";
            view.error = "No se pudo iniciar el audio. Inténtalo de nuevo.";
        } else {
            view.excerpt = app->voice_info.reply[0] ? app->voice_info.reply :
                app->voice_info.transcript;
            view.notice = app->voice_status.text;
            view.error = app->voice_status.text;
        }
        if (now < app->mute_notice_until) {
            view.notice = "Micrófono silenciado";
        }
        voice_view_draw(canvas, &view);
    } else if (screen == SCREEN_WIFI) {
        wifi_view_draw_themed(canvas, &app->setup, tick, app->gentleman);
    } else if (screen == SCREEN_IDLE) {
        if (app->screen.network) {
            idle_view_draw_themed(canvas, (const uint8_t *)app->network_name,
                                  strlen(app->network_name), app->gentleman, !app->clock_valid);
        } else {
            idle_view_draw_themed(canvas, NULL, 0, app->gentleman, !app->clock_valid);
        }
    } else {
        pair_view view = {0};
        view.screen = screen_policy_pair_screen(&app->screen);
        view.name = app->pairing.name;
        view.address = app->pairing.address;
        view.fingerprint = app->pairing.fingerprint;
        view.node_id = app->pairing.node_id;
        view.error_kind = view_error(app->pairing.error);
        view.waiting_clock = now - app->network_started_ms >= 20000 && !board_clock_valid();
        view.tick = tick;
        pair_view_draw_themed(canvas, &view, app->gentleman);
    }
}

static int bound_at_boot(void)
{
    const size_t bound_capacity = 65536u - RECORD_HEADER_SIZE;
    uint8_t *bound_data = heap_caps_malloc(bound_capacity, MALLOC_CAP_SPIRAM | MALLOC_CAP_8BIT);
    uint8_t *key = heap_caps_malloc(NOVA_IDENTITY_KEY_DER_MAX, MALLOC_CAP_SPIRAM | MALLOC_CAP_8BIT);
    int bound = 0;
    if (bound_data && key) {
        size_t bound_len = 0;
        size_t key_len = 0;
        bound_record record;
        int bound_result = identity_store_load(RECORD_BOUND, bound_data, bound_capacity,
                                               &bound_len);
        int key_result = identity_store_load(RECORD_KEY, key, NOVA_IDENTITY_KEY_DER_MAX, &key_len);
        if (bound_result == IDENTITY_OK && key_result == IDENTITY_OK &&
            bound_record_decode(&record, bound_data, bound_len)) bound = 1;
    }
    if (bound_data) {
        wipe(bound_data, bound_capacity);
        free(bound_data);
    }
    if (key) {
        wipe(key, NOVA_IDENTITY_KEY_DER_MAX);
        free(key);
    }
    return bound;
}

static void initialize_app(app_state *app, uint64_t now)
{
    app->muted = boot_muted;
    (void)store_load_style(&app->gentleman);
    app->last_activity = now;
    app->page_at = now;
    (void)board_clock_text(app->clock_text, sizeof app->clock_text,
                           app->date_text, sizeof app->date_text);
    unsigned stored_volume = 70, stored_restore = 0;
    (void)store_load_volume(&stored_volume, &stored_restore);
    volume_mute_load(&app->volume, stored_volume, stored_restore);
    audio_set_volume(app->volume.volume);
    app->bound = bound_at_boot();
    if (service_started) {
        nova_service_bound(app->bound);
    }
    static wifi_networks saved;
    int have_saved = store_load_networks(&saved);
    net_policy_init(&app->policy, &saved);
    if (have_saved) {
        memcpy(app->network_name, saved.items[0].ssid, saved.items[0].ssid_len);
        app->network_name[saved.items[0].ssid_len] = 0;
    }
    wifi_networks_wipe(&saved);
    wifi_setup_init(&app->setup);
    uint32_t generation = net_policy_boot(&app->policy);
    if (generation) {
        run_policy(app);
        app->setup_visible = 1;
        app->setup.screen = WIFI_CONNECTING;
        app->setup.automatic = 1;
        app->setup.ssid_len = app->policy.saved.ssid_len;
        memcpy(app->setup.ssid, app->policy.saved.ssid, app->setup.ssid_len);
    } else {
        app->setup_visible = 1;
        wifi_action action = wifi_setup_start(&app->setup);
        dispatch(app, &action, now);
    }
}

static int update_boot_button(app_state *app, uint64_t now)
{
    if (!boot_available) return 0;
    int was_down = app->boot.stable_down;
    boot_action action = boot_button_update(&app->boot, !gpio_get_level(0), now);
    if (!was_down && app->boot.stable_down) {
        power_board_raise();
        app->last_activity = now;
    }
    if (action == BOOT_SHORT) {
        if (app->links_visible) close_links(app);
        app->settings_visible = 0;
        screen_choice screen = screen_policy_choose(&app->screen, app->setup_visible, now);
        if (voice_visible(app, screen)) {
            handle_voice_button(app, VOICE_BUTTON_ACTION, now);
            return 1;
        }
    } else if (action == BOOT_HOLD) {
        if (app->muted) {
            app->mute_notice_until = now + 4000;
            return 1;
        }
        if (app->test_state != AUDIO_TEST_IDLE || app->test_waiting) {
            return 0;
        }
        app->test_hidden = 0;
        if (service_started) {
            nova_service_pause(1);
            app->test_waiting = 1;
            app->test_owns_pause = 1;
            app->test_wait_at = now;
        } else {
            (void)audio_test_start();
        }
        return 1;
    }
    return 0;
}

static int update_voice(app_state *app, uint64_t now)
{
    int dirty = 0;
    if (!service_started) {
        app->voice_status = (voice_status){VOICE_OFFLINE, 0, "Audio no disponible"};
        return 0;
    }
    uint32_t previous = app->voice_info.change;
    nova_voice_state previous_voice = app->voice_info.voice_state;
    nova_service_get(&app->voice_info);
    app->quiet = app->voice_info.quiet;
    if (app->settings_visible &&
        (previous_voice == NOVA_VOICE_IDLE || previous_voice == NOVA_VOICE_OFFLINE) &&
        (app->voice_info.voice_state == NOVA_VOICE_LISTENING ||
         app->voice_info.voice_state == NOVA_VOICE_THINKING ||
         app->voice_info.voice_state == NOVA_VOICE_SPEAKING)) {
        if (app->links_visible) close_links(app);
        app->settings_visible = 0;
        dirty = 1;
    }
    if (app->voice_info.style_known && app->gentleman != app->voice_info.gentleman) {
        app->gentleman = app->voice_info.gentleman;
        (void)store_save_style(app->gentleman);
        dirty = 1;
    }
    if (app->scroll_reply != app->voice_info.speech_reply) {
        app->scroll_reply = app->voice_info.speech_reply;
        speech_scroll_reset(&app->scroll);
        app->first_line = 0;
        app->scroll_dirty = 1;
    }
    if (strcmp(app->reply, app->voice_info.reply)) {
        memcpy(app->reply, app->voice_info.reply, sizeof app->reply);
        int lines = comic_text_lines(&comic_font_body, app->reply, 260, app->line_offsets, 128);
        app->line_count = lines > 128 ? 128 : (size_t)lines;
        app->reply_chars = 0;
        for (const unsigned char *p = (const unsigned char *)app->reply; *p; p++) {
            if ((*p & 0xc0) != 0x80) {
                app->reply_chars++;
            }
        }
        app->scroll_dirty = 1;
    }
    if (app->voice_info.voice_state == NOVA_VOICE_SPEAKING) {
        int first = (int)speech_scroll_update(&app->scroll, app->line_count, app->line_offsets,
                                              app->reply_chars, app->voice_info.speech_played,
                                              app->voice_info.speech_total, 3);
        if (first != app->first_line) {
            app->first_line = first;
            app->scroll_dirty = 1;
        }
    }
    memcpy(app->transcript, app->voice_info.transcript, sizeof app->transcript);
    if (!app->voice_seen || previous != app->voice_info.change) {
        app->voice_seen = 1;
        app->notice_at = now;
        app->notice_hidden = 0;
        dirty = 1;
    }
    app->voice_status = voice_status_map(app->voice_info.link_state, app->voice_info.link_reason,
        app->voice_info.voice_state, app->voice_info.voice_reason,
        app->voice_info.transcript[0] != 0, app->voice_info.reply[0] != 0, app->muted);
    int temporary = app->voice_info.link_state == NOVA_LINK_CONNECTED &&
        app->voice_info.voice_state == NOVA_VOICE_IDLE &&
        app->voice_status.text && (!app->muted || app->voice_status.screen == VOICE_ERROR);
    if (temporary && now - app->notice_at >= 4000) {
        if (!app->notice_hidden) {
            app->notice_hidden = 1;
            dirty = 1;
        }
        app->voice_status = (voice_status){VOICE_IDLE, !app->muted, NULL};
    }
    return dirty;
}

static void update_test_pause(app_state *app, uint64_t now)
{
    if (app->test_waiting) {
        if (app->muted) {
            nova_service_pause(0);
            app->test_waiting = 0;
            app->test_owns_pause = 0;
        } else if (now - app->test_wait_at >= 3000) {
            nova_service_pause(0);
            app->test_waiting = 0;
            app->test_owns_pause = 0;
            ESP_LOGW(TAG, "Audio test pause timed out");
        } else if (nova_service_paused()) {
            app->test_waiting = 0;
            if (!audio_test_start()) {
                nova_service_pause(0);
                app->test_owns_pause = 0;
                ESP_LOGW(TAG, "Audio test could not start");
            }
        }
    } else if (app->test_owns_pause &&
               (app->test_state == AUDIO_TEST_IDLE || app->test_state == AUDIO_TEST_ERROR)) {
        nova_service_pause(0);
        app->test_owns_pause = 0;
    }
}

static int panel_ok(esp_err_t error, screen_panel_retry *retry, uint64_t now)
{
    if (error == ESP_OK) {
        return 1;
    }
    if (screen_panel_retry_failed(retry, now)) {
        ESP_LOGE(TAG, "Panel operation failed: %s", esp_err_to_name(error));
        (void)panel_sleep(0);
        (void)panel_backlight(100);
    }
    return 0;
}

static void ui_task(void *arg)
{
    (void)arg;
    uint16_t *pixels = heap_caps_calloc(320 * 480, sizeof *pixels,
                                        MALLOC_CAP_SPIRAM | MALLOC_CAP_8BIT);
    if (!pixels) {
        ESP_LOGE(TAG, "Cannot allocate framebuffer");
        vTaskDelete(NULL);
        return;
    }
    static EXT_RAM_BSS_ATTR app_state app;
    initialize_app(&app, (uint64_t)esp_timer_get_time() / 1000);
    ui_canvas canvas;
    ui_canvas_init(&canvas, pixels);
    int dirty = 1;
    unsigned tick = 0;
    int last_x = -1;
    int last_y = -1;
    int64_t animation_at = esp_timer_get_time();
    int64_t heap_at = animation_at;
    uint64_t comic_before = 0;
    uint64_t comic_frame_at = 0;
    unsigned frames = 0;
    uint64_t full_draw_us = 0;
    uint64_t full_flush_us = 0;
    uint64_t anim_draw_us = 0;
    uint64_t anim_flush_us = 0;
    settings_view last_settings = {0};
    char last_settings_network[33] = {0};
    static tailscale_status last_tailscale;
    uint64_t tailscale_at = 0;
    int previous_links_visible = 0;
    links_screen previous_links_screen = LINKS_HOME;
    links_view last_links = {0};
    int links_drawn = 0;
    int settings_drawn = 0;
    comic_screen previous_comic = COMIC_OFFLINE;
    int previous_away = 0;
    screen_choice last_screen = SCREEN_WIFI;
    audio_test_state last_test = AUDIO_TEST_IDLE;
    uint64_t error_at = 0;
    uint64_t level_at = (uint64_t)animation_at / 1000;
    uint64_t level_ms[3] = {0};
    screen_level level = SCREEN_ON;
    screen_panel_retry panel_retry = {0};
    int sleeping = 0;
    int apply_light = 0;
    char dim_clock[6] = {0};
    for (;;) {
        int64_t now_us = esp_timer_get_time();
        uint64_t now = (uint64_t)now_us / 1000;
        if (app.screen.network) tailscale_network_up();
        app.test_state = audio_test_status();
        if (update_voice(&app, now)) dirty = 1;
        unsigned succeeded;
        if (link_reset_poll(&succeeded)) {
            app.reset_running = 0;
            if (link_reset_nova_gone()) app.nova_unlinked = 1;
            links_result(&app.links, succeeded);
            app.links_visible = 1;
            app.settings_visible = 1;
            app.settings_activity = now;
            if (app.nova_unlinked) app.restart_at = now + 20000;
            if (!app.nova_unlinked) {
                if (app.pairing_stopped && app.screen.network) {
                    app.pairing_stopped = 0;
                    set_network(&app, 1, app.network_ip, now);
                } else {
                    app.pairing_stopped = 0;
                    if (service_started && app.screen.network) nova_service_network(1);
                }
            }
            dirty = 1;
        }
        if (!app.reset_running && app.restart_at && now >= app.restart_at) esp_restart();
        net_event network;
        while (wifi_driver_poll(&network)) {
            network_event(&app, &network, now);
            dirty = 1;
        }
        pair_event pairing;
        while (pair_service_poll(&pairing)) {
            pairing_event(&app, &pairing, now);
            dirty = 1;
        }
        (void)net_policy_tick(&app.policy, now);
        run_policy(&app);
        if (app.network_save_pending && app.screen.network &&
            now - app.network_save_at >= 30000) {
            app.network_save_pending =
                store_save_networks(&app.policy.networks) == STORE_NOT_SAVED;
            app.network_save_at = now;
        }
        if (app.links_visible && (!previous_links_visible || now - tailscale_at >= 500)) {
            tailscale_get(&app.tailscale);
            tailscale_at = now;
            if (app.links.screen != LINKS_QR)
                wipe(app.tailscale.login_url, sizeof app.tailscale.login_url);
        }
        if (app.links_visible && (app.links.screen == LINKS_BUSY ||
            (app.links.screen == LINKS_QR && now - app.links_since < 300000))) {
            app.settings_activity = now;
            app.last_activity = now;
        }
        int event = 0;
        int x = 0;
        int y = 0;
        wifi_touch_phase phase;
        esp_err_t error = touch_poll(&event, &phase, &x, &y);
        if (update_boot_button(&app, now)) dirty = 1;
        int touch_edge = error == ESP_OK && event && phase == WIFI_DOWN;
        screen_power_input power_input = {0};
        power_input.now_ms = now;
        power_input.last_activity_ms = app.last_activity;
        power_input.touch = touch_edge;
        power_input.voice_active = !app.voice_info.notice &&
            (app.voice_info.voice_state == NOVA_VOICE_LISTENING ||
             app.voice_info.voice_state == NOVA_VOICE_THINKING ||
             app.voice_info.voice_state == NOVA_VOICE_SPEAKING);
        power_input.attention = app.voice_info.notice;
        power_input.needs_user = app.setup_visible || !app.bound ||
            app.voice_status.screen == VOICE_ERROR ||
            app.voice_info.link_state != NOVA_LINK_CONNECTED;
        power_input.quiet = app.quiet;
        power_input.clock_valid = app.clock_valid;
        screen_power_output power = screen_power_tick(&app.power, &power_input);
        if (power.consume_touch) {
            app.consume_touch = 1;
        }
        if (touch_edge) {
            power_board_raise();
            app.last_activity = now;
        }
        if (screen_panel_retry_due(&panel_retry, now)) {
            esp_err_t wake_error = panel_sleep(0);
            esp_err_t light_error = panel_backlight(100);
            if (wake_error == ESP_OK && light_error == ESP_OK) {
                screen_panel_retry_recovered(&panel_retry);
                sleeping = 0;
                dirty = 1;
            }
        }
        if (!panel_retry.failed && power.level != level) {
            if (power.level != SCREEN_OFF) {
                power_board_raise();
            }
            level_ms[level] += now - level_at;
            level_at = now;
            level = power.level;
            const char *reason = power_input.touch ? "touch" :
                power_input.voice_active ? "voice" : power_input.attention ? "attention" :
                power_input.needs_user ? "needs_user" : power_input.quiet ? "quiet" : "idle";
            ESP_LOGI(TAG, "screen level=%d reason=%s", (int)level, reason);
            if (level == SCREEN_OFF) {
                if (panel_ok(panel_backlight(0), &panel_retry, now) &&
                    panel_ok(panel_sleep(1), &panel_retry, now)) {
                    sleeping = 1;
                }
            } else {
                if (sleeping && panel_ok(panel_sleep(0), &panel_retry, now)) {
                    sleeping = 0;
                }
                dirty = 1;
                apply_light = 1;
            }
        }
        if (panel_retry.failed && level != SCREEN_ON) {
            level_ms[level] += now - level_at;
            level_at = now;
            level = SCREEN_ON;
            apply_light = 0;
            dirty = 1;
        }
        /* The dim clock redraws only when its minute changes; it has no animation. */
        power_board_ui(power_policy_screen_active(level == SCREEN_ON, level == SCREEN_DIM, false),
                       app.setup_visible || !app.bound);
        if (error == ESP_OK && event && app.consume_touch) {
            if (phase == WIFI_UP) {
                app.consume_touch = 0;
            }
        } else if (error == ESP_OK && event &&
            (phase != WIFI_MOVE || x != last_x || y != last_y)) {
            int was_settings = app.settings_visible;
            int was_links = app.links_visible;
            settings_hit old_pressed = app.settings_pressed;
            unsigned old_volume = app.volume.volume;
            int old_muted = app.muted;
            int old_failed = app.voice_info.style_failed;
            handle_touch(&app, phase, x, y, now);
            if (was_links || app.links_visible || !was_settings || !app.settings_visible || old_pressed != app.settings_pressed ||
                old_volume != app.volume.volume || old_muted != app.muted ||
                old_failed != app.voice_info.style_failed) {
                dirty = 1;
            }
            last_x = x;
            last_y = y;
        }
        if (app.settings_visible && now - app.settings_activity >= 60000) {
            if (app.links_visible) close_links(&app);
            app.settings_visible = 0;
            dirty = 1;
        }
        if (previous_links_visible && previous_links_screen == LINKS_QR &&
            (!app.links_visible || app.links.screen != LINKS_QR)) {
            wipe(app.tailscale.login_url, sizeof app.tailscale.login_url);
            wipe(last_tailscale.login_url, sizeof last_tailscale.login_url);
            links_data(&app);
            links_update(&app.links);
        }
        if (app.links_visible && app.links.screen == LINKS_QR &&
            (!previous_links_visible || previous_links_screen != LINKS_QR)) {
            app.links_since = now;
            tailscale_at = 0;
        }
        previous_links_visible = app.links_visible;
        previous_links_screen = app.links.screen;
        if (app.mute_notice_until && now >= app.mute_notice_until) {
            app.mute_notice_until = 0;
            dirty = 1;
        }
        update_test_pause(&app, now);
        if (app.volume_dirty && now - app.volume_changed_ms >= 1000) {
            if (store_save_volume(app.volume.volume, app.volume.restore)) app.volume_dirty = 0;
            else app.volume_changed_ms = now;
        }
        audio_test_state test = app.test_state;
        if (test != last_test) {
            dirty = 1;
            if (test == AUDIO_TEST_ERROR) error_at = now;
            if (test == AUDIO_TEST_IDLE) app.test_hidden = 0;
            last_test = test;
        }
        if (test == AUDIO_TEST_ERROR && now - error_at >= 4000) audio_test_clear_error();
        char clock_text[6] = {0};
        char date_text[64] = {0};
        int clock_valid = board_clock_text(clock_text, sizeof clock_text, date_text,
                                           sizeof date_text);
        if (clock_valid != app.clock_valid || strcmp(clock_text, app.clock_text) ||
            strcmp(date_text, app.date_text)) {
            app.clock_valid = clock_valid;
            memcpy(app.clock_text, clock_text, sizeof clock_text);
            memcpy(app.date_text, date_text, sizeof date_text);
            dirty = 1;
        }
        screen_choice current = screen_policy_choose(&app.screen, app.setup_visible, now);
        int comic_visible = voice_visible(&app, current) && !test_visible(&app) &&
            !app.settings_visible;
        comic_view comic = current_comic_view(&app, now);
        if (comic_visible && (comic.screen != previous_comic || comic.away != previous_away)) {
            dirty = 1;
        }
        previous_comic = comic.screen;
        previous_away = comic.away;
        if (current != last_screen) dirty = 1;
        last_screen = current;
        if (now_us - animation_at >= 125000) {
            animation_at = now_us;
            tick++;
            if ((current_voice_screen(&app) == VOICE_LISTENING &&
                 voice_visible(&app, current) && test_visible(&app)) ||
                (current == SCREEN_WIFI && (app.setup.screen == WIFI_SEARCHING ||
                                             app.setup.screen == WIFI_CONNECTING)) ||
                (current == SCREEN_PAIR &&
                 (screen_policy_pair_screen(&app.screen) == PAIR_PREPARING ||
                  screen_policy_pair_screen(&app.screen) == PAIR_ACTIVE))) {
                dirty = 1;
            }
        }
        if (now_us - heap_at >= 60000000) {
            heap_at = now_us;
            tailscale_log("periodic");
            level_ms[level] += now - level_at;
            level_at = now;
            ESP_LOGI(TAG, "screen seconds on=%u dim=%u off=%u",
                     (unsigned)(level_ms[SCREEN_ON] / 1000),
                     (unsigned)(level_ms[SCREEN_DIM] / 1000),
                     (unsigned)(level_ms[SCREEN_OFF] / 1000));
            memset(level_ms, 0, sizeof level_ms);
            ESP_LOGI(TAG, "comic frames=%u full_draw_ms=%u full_flush_ms=%u "
                     "anim_draw_ms=%u anim_flush_ms=%u", frames,
                     (unsigned)((full_draw_us + 999) / 1000),
                     (unsigned)((full_flush_us + 999) / 1000),
                     (unsigned)((anim_draw_us + 999) / 1000),
                     (unsigned)((anim_flush_us + 999) / 1000));
            frames = 0;
            full_draw_us = 0;
            full_flush_us = 0;
            anim_draw_us = 0;
            anim_flush_us = 0;
        }
        if (level == SCREEN_DIM) {
            dirty = apply_light || strcmp(dim_clock, app.clock_text);
        } else if (level == SCREEN_OFF) {
            dirty = 0;
        }
        if (level == SCREEN_ON && app.links_visible) {
            links_data(&app);
            links_update(&app.links);
            int changed = !links_drawn || last_links.screen != app.links.screen ||
                last_links.pressed != app.links.pressed || last_links.targets != app.links.targets ||
                last_links.done != app.links.done || last_links.failed != app.links.failed ||
                last_links.nova_linked != app.links.nova_linked ||
                last_links.tailscale_identity != app.links.tailscale_identity ||
                last_tailscale.state != app.tailscale.state ||
                strcmp(last_tailscale.ip, app.tailscale.ip) ||
                strcmp(last_tailscale.login_url, app.tailscale.login_url);
            dirty = dirty || changed;
            settings_drawn = 0;
        } else if (level == SCREEN_ON && app.settings_visible) {
            tailscale_get(&app.tailscale);
            wipe(app.tailscale.login_url, sizeof app.tailscale.login_url);
            links_drawn = 0;
            int changed = !settings_drawn || last_settings.volume != app.volume.volume ||
                last_settings.muted != app.muted || last_settings.gentleman != app.gentleman ||
                last_settings.style_failed != app.voice_info.style_failed ||
                last_settings.quiet != app.voice_info.quiet ||
                last_settings.quiet_supported != app.voice_info.quiet_supported ||
                last_settings.quiet_failed != app.voice_info.quiet_failed ||
                last_settings.pressed != app.settings_pressed ||
                last_tailscale.state != app.tailscale.state ||
                strcmp(last_tailscale.ip, app.tailscale.ip) ||
                strcmp(last_tailscale.name, app.tailscale.name) ||
                strcmp(last_settings_network, app.network_name);
            dirty = dirty || changed;
        } else {
            settings_drawn = 0;
            links_drawn = 0;
        }
        if (dirty) {
            if (app.links_visible) {
                links_data(&app);
                last_links = app.links;
                last_tailscale = app.tailscale;
                links_drawn = 1;
            } else if (app.settings_visible) {
                last_settings.volume = app.volume.volume;
                last_settings.muted = app.muted;
                last_settings.gentleman = app.gentleman;
                last_settings.style_failed = app.voice_info.style_failed;
                last_settings.quiet = app.voice_info.quiet;
                last_settings.quiet_supported = app.voice_info.quiet_supported;
                last_settings.quiet_failed = app.voice_info.quiet_failed;
                last_settings.pressed = app.settings_pressed;
                memcpy(last_settings_network, app.network_name, sizeof last_settings_network);
                last_tailscale = app.tailscale;
                settings_drawn = 1;
            }
            int64_t started = esp_timer_get_time();
            if (level == SCREEN_DIM) {
                comic_view night = {0};
                night.screen = COMIC_NIGHT;
                night.time = app.clock_text;
                night.date = app.date_text;
                comic_view_draw(&canvas, &night, 0);
                memcpy(dim_clock, app.clock_text, sizeof dim_clock);
            } else {
                draw_screen(&canvas, &app, now, tick);
            }
            int64_t drawn = esp_timer_get_time();
            error = panel_flush(&canvas);
            int64_t flushed = esp_timer_get_time();
            if (panel_ok(error, &panel_retry, now) && apply_light && !panel_retry.failed) {
                panel_ok(panel_backlight(level == SCREEN_DIM ? SCREEN_DIM_PERCENT : 100),
                         &panel_retry, now);
            }
            apply_light = 0;
            if (comic_visible) {
                frames++;
                uint64_t drawing = (uint64_t)(drawn - started);
                uint64_t flushing = (uint64_t)(flushed - drawn);
                if (drawing > full_draw_us) {
                    full_draw_us = drawing;
                }
                if (flushing > full_flush_us) {
                    full_flush_us = flushing;
                }
                comic_before = now - app.page_at;
                comic_frame_at = now;
            }
            app.scroll_dirty = 0;
            dirty = 0;
        } else if (level == SCREEN_ON && comic_visible &&
                   (app.scroll_dirty || now - comic_frame_at >= 83)) {
            int64_t started = esp_timer_get_time();
            uint64_t comic_now = now - app.page_at;
            int changed = comic_view_animate(&canvas, &comic, comic_before, comic_now);
            if (app.scroll_dirty) {
                changed |= comic_view_scroll(&canvas, &comic, comic_now, NULL, NULL);
                app.scroll_dirty = 0;
            }
            comic_before = comic_now;
            comic_frame_at = now;
            if (changed) {
                if (comic.screen == COMIC_LISTENING || comic.screen == COMIC_FOLLOW_UP) {
                    canvas.clip_left = 220;
                    canvas.clip_top = 140;
                    canvas.clip_right = 280;
                    canvas.clip_bottom = 200;
                    comic_view_draw(&canvas, &comic, comic_now);
                    canvas.clip_left = 0;
                    canvas.clip_top = 0;
                    canvas.clip_right = 320;
                    canvas.clip_bottom = 480;
                }
                int64_t drawn = esp_timer_get_time();
                error = panel_flush(&canvas);
                int64_t flushed = esp_timer_get_time();
                panel_ok(error, &panel_retry, now);
                frames++;
                uint64_t drawing = (uint64_t)(drawn - started);
                uint64_t flushing = (uint64_t)(flushed - drawn);
                if (drawing > anim_draw_us) {
                    anim_draw_us = drawing;
                }
                if (flushing > anim_flush_us) {
                    anim_flush_us = flushing;
                }
            }
        }
        vTaskDelay(pdMS_TO_TICKS(level == SCREEN_ON ? 15 : 50));
    }
}

#if NOVA_WAKE_SELFTEST
#include "nova_wake_selftest.h"
#endif

void app_main(void)
{
    gpio_config_t amp = {.pin_bit_mask = 1ULL << 1, .mode = GPIO_MODE_OUTPUT};
    ESP_ERROR_CHECK(gpio_set_level(1, 1));
    ESP_ERROR_CHECK(gpio_config(&amp));
    gpio_config_t boot = {.pin_bit_mask = 1ULL << 0, .mode = GPIO_MODE_INPUT};
    boot_available = gpio_config(&boot) == ESP_OK;
    ESP_ERROR_CHECK(touch_init());
    ESP_ERROR_CHECK(panel_init());
    (void)store_init();
    identity_store_init();
    (void)store_load_muted(&boot_muted);
    nova_service_mute(boot_muted);
    ESP_ERROR_CHECK(pair_alloc_init() == 0 ? ESP_OK : ESP_FAIL);
    ESP_ERROR_CHECK(pair_service_init());
    ESP_ERROR_CHECK(wifi_driver_init());
    if (audio_init() != ESP_OK) {
        ESP_LOGW(TAG, "Audio unavailable");
    } else if (nova_service_init() == ESP_OK) {
        service_started = 1;
    } else {
        ESP_LOGW(TAG, "Nova service unavailable");
    }
    if (xTaskCreate(ui_task, "ui", 12288, NULL, 5, NULL) != pdPASS) {
        ESP_LOGE(TAG, "Cannot start UI task");
    }
#if NOVA_WAKE_SELFTEST
    nova_wake_selftest_start();
#endif
}
