#ifndef BOARD_WIFI_H
#define BOARD_WIFI_H
#include "esp_err.h"
#include "ui/wifi_portable.h"

typedef enum { NET_EVENT_SCAN, NET_EVENT_CONNECTED, NET_EVENT_FAILED } net_event_kind;
typedef struct {
    net_event_kind kind;
    uint32_t generation;
    wifi_error error;
    uint32_t ipv4;
} net_event;

esp_err_t wifi_driver_init(void);
void wifi_driver_scan(uint32_t request);
size_t wifi_driver_scan_copy(wifi_ap *out, size_t max);
void wifi_driver_connect(const wifi_credentials *c, uint32_t generation, int setup_attempt);
void wifi_driver_stop(void);
int wifi_driver_poll(net_event *event);
#endif
