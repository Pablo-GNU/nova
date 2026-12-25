#ifndef BOARD_PAIR_SERVICE_H
#define BOARD_PAIR_SERVICE_H
#include <stdint.h>
#include "esp_err.h"

typedef enum { PAIR_EVENT_PREPARING, PAIR_EVENT_READY, PAIR_EVENT_ACTIVE,
               PAIR_EVENT_BOUND, PAIR_EVENT_ERROR } pair_event_state;
typedef enum { PAIR_ERROR_NONE, PAIR_ERROR_STORAGE, PAIR_ERROR_RESOURCE,
               PAIR_ERROR_NETWORK } pair_event_error;
typedef struct {
    pair_event_state state;
    pair_event_error error;
    uint32_t generation;
    int paired_in_boot;
    char name[16];
    char address[32];
    char fingerprint[97];
    char node_id[256];
} pair_event;

esp_err_t pair_service_init(void);
uint32_t pair_service_network(int up, uint32_t ipv4);
void pair_service_retry(void);
int pair_service_poll(pair_event *event);
#endif
