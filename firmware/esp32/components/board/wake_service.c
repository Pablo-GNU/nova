#include "wake_service.h"

#include <stdatomic.h>
#include <string.h>

#include "audio.h"
#include "esp_heap_caps.h"
#include "esp_log.h"
#include "esp_timer.h"
#include "freertos/FreeRTOS.h"
#include "freertos/idf_additions.h"
#include "freertos/stream_buffer.h"
#include "freertos/task.h"
#include "nova_service.h"
#include "nova_wake_features.h"
#include "nova_wake_model.h"

#define STREAM_BYTES 16000u
#define REPORT_MS 60000u

static StreamBufferHandle_t stream;
static atomic_bool lost;
static atomic_uint losses;
static portMUX_TYPE facts_lock = portMUX_INITIALIZER_UNLOCKED;
static nova_wake_facts facts;
static nova_wake_features features;
static nova_wake_model *model;

typedef struct {
    nova_wake_detector detector;
    int8_t input[120];
    unsigned frames;
    bool ready;
    bool heard;
    bool failed;
    unsigned mean;
    unsigned peak;
    unsigned invokes;
    unsigned detections;
    uint64_t total_us;
    unsigned max_us;
} wake_state;

static void tap(void *context, const int16_t *mono, size_t count)
{
    (void)context;
    size_t bytes = count * sizeof(*mono);
    if (xStreamBufferSpacesAvailable(stream) < bytes ||
        xStreamBufferSend(stream, mono, bytes, 0) != bytes) {
        atomic_store(&lost, true);
        atomic_fetch_add(&losses, 1);
    }
}

static void frame_ready(void *context, const int8_t values[40])
{
    wake_state *state = context;
    if (state->failed) {
        return;
    }
    memcpy(state->input + state->frames * 40, values, 40);
    state->frames++;
    if (state->frames != 3) {
        return;
    }
    state->frames = 0;
    uint8_t output = 0;
    int64_t start = esp_timer_get_time();
    int ok = nova_wake_model_invoke(model, state->input, &output);
    unsigned elapsed = (unsigned)(esp_timer_get_time() - start);
    state->invokes++;
    state->total_us += elapsed;
    if (elapsed > state->max_us) {
        state->max_us = elapsed;
    }
    if (!ok) {
        state->failed = true;
        return;
    }
    if (state->ready) {
        bool heard = nova_wake_decide(&state->detector, output);
        if (state->detector.count == NOVA_WAKE_WINDOW) {
            unsigned mean = state->detector.sum / NOVA_WAKE_WINDOW;
            if (mean > state->peak) {
                state->peak = mean;
            }
            if (heard) {
                state->heard = true;
                state->mean = mean;
            }
        }
    }
}

static void wake_task(void *arg)
{
    (void)arg;
    wake_state state = {0};
    nova_wake_gate_state gate = {0};
    nova_wake_detector_init(&state.detector, NOVA_WAKE_CUTOFF);
    int16_t block[160];
    uint32_t last_report = (uint32_t)(esp_timer_get_time() / 1000);
    for (;;) {
        size_t bytes = xStreamBufferReceive(stream, block, sizeof(block), pdMS_TO_TICKS(100));
        nova_wake_facts copy;
        portENTER_CRITICAL(&facts_lock);
        copy = facts;
        portEXIT_CRITICAL(&facts_lock);
        uint32_t now = (uint32_t)(esp_timer_get_time() / 1000);
        bool was_open = nova_wake_gate_is_open(&gate);
        state.ready = nova_wake_gate_update(&gate, &state.detector, &copy, now);
        bool open = nova_wake_gate_is_open(&gate);
        if (open && !state.failed) {
            bool had_loss = atomic_exchange(&lost, false);
            if (!was_open || had_loss) {
                nova_wake_features_reset(&features);
                nova_wake_reset(&state.detector);
                state.frames = 0;
                if (!nova_wake_model_reset(model)) {
                    state.failed = true;
                }
                if (had_loss) {
                    gate.open = false;
                }
            } else if (bytes) {
                nova_wake_features_process(&features, block, bytes / sizeof(block[0]),
                                           frame_ready, &state);
            }
            if (state.heard) {
                state.heard = false;
                if (!state.failed && nova_wake_gate_is_open(&gate)) {
                    state.detections++;
                    ESP_LOGI("wake", "wake: heard mean=%u", state.mean);
                    nova_service_wake(state.mean);
                }
            }
        }
        portENTER_CRITICAL(&facts_lock);
        audio_preroll_enable(nova_wake_gate_is_open(&gate) && !state.failed &&
                             nova_wake_gate(&facts, now));
        portEXIT_CRITICAL(&facts_lock);
        if ((uint32_t)(now - last_report) >= REPORT_MS) {
            unsigned average = state.invokes ? (unsigned)(state.total_us / state.invokes) : 0;
            ESP_LOGI("wake", "wake: open=%d invokes=%u detections=%u lost=%u avg_us=%u "
                     "max_us=%u stack=%u peak=%u", open, state.invokes, state.detections,
                     atomic_exchange(&losses, 0), average, state.max_us,
                     (unsigned)uxTaskGetStackHighWaterMark(NULL), state.peak);
            state.invokes = 0;
            state.detections = 0;
            state.total_us = 0;
            state.max_us = 0;
            state.peak = 0;
            last_report = now;
        }
    }
}

bool nova_wake_service_start(void)
{
    if (stream) {
        return false;
    }
    if (!nova_wake_features_init(&features)) {
        goto fail;
    }
    model = nova_wake_model_create();
    if (!model) {
        goto fail;
    }
    stream = xStreamBufferCreateWithCaps(STREAM_BYTES, 1, MALLOC_CAP_SPIRAM | MALLOC_CAP_8BIT);
    if (!stream) {
        stream = xStreamBufferCreateWithCaps(STREAM_BYTES, 1,
                                             MALLOC_CAP_INTERNAL | MALLOC_CAP_8BIT);
    }
    if (!stream) {
        goto fail;
    }
    if (xTaskCreatePinnedToCoreWithCaps(wake_task, "nova-wake", 8192, NULL, 4, NULL, 1,
                                        MALLOC_CAP_INTERNAL | MALLOC_CAP_8BIT) != pdPASS) {
        goto fail;
    }
    audio_set_tap(tap, NULL);
    return true;

fail:
    ESP_LOGE("wake", "wake: initialization failed");
    if (stream) {
        vStreamBufferDeleteWithCaps(stream);
        stream = NULL;
    }
    nova_wake_model_destroy(model);
    model = NULL;
    nova_wake_features_free(&features);
    return false;
}

void nova_wake_service_facts(const nova_wake_facts *next)
{
    if (!next) {
        return;
    }
    portENTER_CRITICAL(&facts_lock);
    facts = *next;
    if (!nova_wake_gate(next, (uint32_t)(esp_timer_get_time() / 1000))) {
        audio_preroll_enable(0);
    }
    portEXIT_CRITICAL(&facts_lock);
}
