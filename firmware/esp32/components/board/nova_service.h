#ifndef BOARD_NOVA_SERVICE_H
#define BOARD_NOVA_SERVICE_H

#include <stdint.h>
#include "esp_err.h"
#include "nova/link.h"
#include "nova/voice.h"

#define NOVA_SERVICE_TEXT_SIZE NOVA_TEXT_SIZE

typedef struct {
    nova_link_state link_state;
    nova_link_reason link_reason;
    nova_voice_state voice_state;
    nova_voice_reason voice_reason;
    int muted;
    int follow_up;
    int notice;
    int gentleman;
    int style_known;
    int style_failed;
    int quiet;
    int quiet_supported;
    int quiet_failed;
    unsigned level;
    char transcript[NOVA_SERVICE_TEXT_SIZE];
    char reply[NOVA_SERVICE_TEXT_SIZE];
    uint64_t speech_played;
    uint64_t speech_total;
    uint32_t speech_reply;
    uint32_t change;
} nova_service_info;

esp_err_t nova_service_init(void);
void nova_service_network(int up);
void nova_service_bound(int bound);
void nova_service_press(void);
void nova_service_wake(unsigned mean);
void nova_service_mute(int on);
void nova_service_set_style(int gentleman);
void nova_service_set_quiet(int on);
void nova_service_pause(int on);
int nova_service_paused(void);
void nova_service_get(nova_service_info *out);

#endif
