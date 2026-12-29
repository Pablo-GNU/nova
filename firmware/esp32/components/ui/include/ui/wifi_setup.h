#ifndef UI_WIFI_SETUP_H
#define UI_WIFI_SETUP_H

#include <stddef.h>
#include <stdint.h>

#define WIFI_SAVED_LIMIT 8

typedef struct { uint8_t ssid[32]; uint8_t ssid_len; uint8_t secured; } wifi_saved;

typedef struct {
    uint8_t ssid[32];
    uint8_t ssid_len;
    int8_t rssi;
    enum { WIFI_OPEN, WIFI_SECURED, WIFI_UNSUPPORTED } security;
    uint8_t saved, in_range, open_twin;
} wifi_ap;

typedef enum {
    WIFI_SEARCHING, WIFI_LIST, WIFI_NAME, WIFI_PASSWORD,
    WIFI_CONNECTING, WIFI_CONNECTED, WIFI_ERROR, WIFI_FORGET, WIFI_FORGET_FAILED
} wifi_screen;
typedef enum { WIFI_BAD_PASSWORD, WIFI_NOT_FOUND, WIFI_NO_ADDRESS, WIFI_TIMEOUT } wifi_error;
typedef enum { WIFI_DOWN, WIFI_MOVE, WIFI_UP } wifi_touch_phase;
typedef struct {
    enum { WIFI_ACT_NONE, WIFI_ACT_SCAN, WIFI_ACT_CONNECT, WIFI_ACT_CLOSE,
           WIFI_ACT_CONNECT_SAVED, WIFI_ACT_FORGET, WIFI_ACT_OPEN_SETUP } kind;
    uint8_t ssid[32];
    uint8_t ssid_len;
    char password[64];
} wifi_action;
typedef struct { int x, y, w, h; } wifi_rect;
typedef enum {
    WIFI_BUTTON_RESCAN, WIFI_BUTTON_OTHER, WIFI_BUTTON_SHOW, WIFI_BUTTON_CANCEL,
    WIFI_BUTTON_CONFIRM, WIFI_BUTTON_RETRY, WIFI_BUTTON_CHOOSE, WIFI_BUTTON_CONTINUE,
    WIFI_BUTTON_CLOSE, WIFI_BUTTON_FORGET, WIFI_BUTTON_OTHER_NETWORK
} wifi_button;
typedef enum {
    WIFI_KEY_CHAR, WIFI_KEY_SHIFT, WIFI_KEY_MODE, WIFI_KEY_SPACE, WIFI_KEY_DELETE, WIFI_KEY_EXTRA
} wifi_key_kind;
typedef struct {
    wifi_rect rect;
    wifi_key_kind kind;
    char text[5];
    unsigned page;
} wifi_key;
typedef enum {
    WIFI_AREA_HEADER, WIFI_AREA_LIST, WIFI_AREA_SUBTITLE, WIFI_AREA_NOTE,
    WIFI_AREA_MESSAGE, WIFI_AREA_ANIMATION
} wifi_area;
typedef struct {
    wifi_screen screen;
    wifi_error error;
    wifi_ap aps[32 + WIFI_SAVED_LIMIT];
    wifi_ap scan[32];
    wifi_saved saved[WIFI_SAVED_LIMIT];
    size_t count, scan_count, saved_count;
    int scroll;
    uint8_t ssid[32], ssid_len;
    char password[64];
    uint8_t password_len;
    int secured, show_password, allow_close, automatic, saved_attempt;
    unsigned page;
    unsigned caps_lock;
    unsigned letter_page;
    int down, dragged, down_x, down_y, last_y, pressed;
} wifi_setup;

void wifi_setup_init(wifi_setup *s);
wifi_action wifi_setup_start(wifi_setup *s);
wifi_action wifi_setup_start_allow_close(wifi_setup *s, int allow_close);
void wifi_setup_set_saved(wifi_setup *s, const wifi_saved *saved, size_t count);
void wifi_setup_set_allow_close(wifi_setup *s, int allow);
void wifi_setup_forget_failed(wifi_setup *s);
int wifi_setup_row_forget_rect(const wifi_setup *s, size_t row, wifi_rect *rect);
int wifi_setup_row_forget_pressed(const wifi_setup *s, size_t row);
void wifi_setup_scan_result(wifi_setup *s, const wifi_ap *aps, size_t count);
void wifi_setup_scan_failed(wifi_setup *s);
void wifi_setup_connected(wifi_setup *s);
void wifi_setup_failed(wifi_setup *s, wifi_error error);
void wifi_setup_touch(wifi_setup *s, wifi_touch_phase phase, int x, int y, wifi_action *out);
int wifi_setup_can_confirm(const wifi_setup *s);
int wifi_setup_button_rect(const wifi_setup *s, wifi_button button, wifi_rect *rect);
int wifi_setup_field_rect(const wifi_setup *s, wifi_rect *rect);
int wifi_setup_area_rect(const wifi_setup *s, wifi_area area, wifi_rect *rect);
size_t wifi_setup_key_count(const wifi_setup *s);
int wifi_setup_key_at(const wifi_setup *s, size_t index, wifi_key *key);
int wifi_setup_row_rect(const wifi_setup *s, size_t row, wifi_rect *rect);
int wifi_setup_scroll_max(const wifi_setup *s);
int wifi_setup_button_pressed(const wifi_setup *s, wifi_button button);
int wifi_setup_key_pressed(const wifi_setup *s, size_t index);
int wifi_setup_row_pressed(const wifi_setup *s, size_t row);
/* CONNECT contains a password copy: the caller must securely wipe the action. */
void wifi_setup_wipe(wifi_setup *s);
#endif
