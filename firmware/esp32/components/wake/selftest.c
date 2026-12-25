#include "nova_wake_selftest.h"

#include <stdbool.h>
#include <stdint.h>
#include <string.h>

#include "esp_heap_caps.h"
#include "esp_log.h"
#include "esp_timer.h"
#include "freertos/FreeRTOS.h"
#include "freertos/task.h"
#include "nova_wake_features.h"
#include "nova_wake_model.h"
#include "selftest_audio.h"
#include "selftest_expected.h"

#define BLOCKS 600
#define OUTPUT_COUNT (sizeof(nova_wake_expected_outputs) / sizeof(nova_wake_expected_outputs[0]))

static const char *const tag = "wake";

typedef struct {
    nova_wake_model *model;
    int8_t input[120];
    unsigned frames;
    unsigned count;
    uint32_t hash;
    uint8_t outputs[OUTPUT_COUNT];
    uint64_t invoke_total;
    uint32_t invoke_max;
    bool failed;
} pass_state;

static void frame_ready(void *context, const int8_t values[40])
{
    pass_state *pass = context;
    for (unsigned i = 0; i < 40; ++i) {
        pass->hash = (pass->hash ^ (uint8_t)values[i]) * UINT32_C(16777619);
    }
    memcpy(pass->input + pass->frames * 40, values, 40);
    if (++pass->frames != 3) {
        return;
    }
    pass->frames = 0;
    if (pass->count >= OUTPUT_COUNT) {
        pass->failed = true;
        return;
    }
    int64_t start = esp_timer_get_time();
    int ok = nova_wake_model_invoke(pass->model, pass->input, &pass->outputs[pass->count]);
    uint32_t elapsed = (uint32_t)(esp_timer_get_time() - start);
    pass->invoke_total += elapsed;
    if (elapsed > pass->invoke_max) {
        pass->invoke_max = elapsed;
    }
    if (!ok) {
        pass->failed = true;
        return;
    }
    ++pass->count;
}

static bool run_pass(nova_wake_features *features, pass_state *pass, uint64_t *feature_total,
                     uint32_t *feature_max)
{
    nova_wake_test_audio generator;
    nova_wake_test_audio_init(&generator);
    pass->hash = UINT32_C(2166136261);
    for (unsigned block = 0; block < BLOCKS; ++block) {
        int16_t samples[80];
        for (unsigned i = 0; i < 80; ++i) {
            samples[i] = nova_wake_test_audio_next(&generator);
        }
        uint64_t invoke_before = pass->invoke_total;
        int64_t start = esp_timer_get_time();
        nova_wake_features_process(features, samples, 80, frame_ready, pass);
        uint32_t elapsed = (uint32_t)(esp_timer_get_time() - start -
                                      (int64_t)(pass->invoke_total - invoke_before));
        *feature_total += elapsed;
        if (elapsed > *feature_max) {
            *feature_max = elapsed;
        }
        if (pass->failed) {
            return false;
        }
        if ((block + 1) % 10 == 0) {
            vTaskDelay(1);
        }
    }
    return pass->count == OUTPUT_COUNT;
}

static void selftest_task(void *arg)
{
    (void)arg;
    int internal_before = (int)heap_caps_get_free_size(MALLOC_CAP_INTERNAL | MALLOC_CAP_8BIT);
    int psram_before = (int)heap_caps_get_free_size(MALLOC_CAP_SPIRAM | MALLOC_CAP_8BIT);
    nova_wake_features features = {0};
    bool features_ready = nova_wake_features_init(&features);
    nova_wake_model *model = features_ready ? nova_wake_model_create() : NULL;
    pass_state first = {.model = model};
    pass_state second = {.model = model};
    uint64_t feature_total = 0;
    uint32_t feature_max = 0;
    if (!features_ready || !model) {
        ESP_LOGE(tag, "wake selftest: initialization failed");
    } else {
        int internal_used = internal_before -
            (int)heap_caps_get_free_size(MALLOC_CAP_INTERNAL | MALLOC_CAP_8BIT);
        int psram_used = psram_before -
            (int)heap_caps_get_free_size(MALLOC_CAP_SPIRAM | MALLOC_CAP_8BIT);
        bool ok = run_pass(&features, &first, &feature_total, &feature_max);
        nova_wake_features_reset(&features);
        ok = nova_wake_model_reset(model) && ok;
        if (ok) {
            ok = run_pass(&features, &second, &feature_total, &feature_max);
        }
        if (!ok) {
            ESP_LOGE(tag, "wake selftest: pass failed");
        } else {
            unsigned different = 0;
            unsigned largest = 0;
            for (unsigned i = 0; i < first.count; ++i) {
                int difference = (int)first.outputs[i] - (int)nova_wake_expected_outputs[i];
                unsigned magnitude = (unsigned)(difference < 0 ? -difference : difference);
                different += magnitude != 0;
                if (magnitude > largest) {
                    largest = magnitude;
                }
            }
            bool repeat = first.hash == second.hash && first.count == second.count &&
                memcmp(first.outputs, second.outputs, first.count) == 0;
            ESP_LOGI(tag, "wake selftest: arena=%u internal=%d psram=%d stack=%u",
                     (unsigned)nova_wake_model_arena_used(model), internal_used, psram_used,
                     (unsigned)uxTaskGetStackHighWaterMark(NULL));
            ESP_LOGI(tag, "wake selftest: features avg=%u max=%u us per 5 ms, "
                     "invoke avg=%u max=%u us per 30 ms",
                     (unsigned)(feature_total / (2 * BLOCKS)), (unsigned)feature_max,
                     (unsigned)((first.invoke_total + second.invoke_total) /
                                (first.count + second.count)),
                     (unsigned)(first.invoke_max > second.invoke_max ? first.invoke_max :
                                second.invoke_max));
            ESP_LOGI(tag, "wake selftest: features hash %s, outputs=%u different=%u "
                     "largest=%u, repeat %s",
                     first.hash == NOVA_WAKE_EXPECTED_FEATURE_HASH ? "match" : "differs",
                     first.count, different, largest, repeat ? "match" : "differs");
        }
    }
    nova_wake_model_destroy(model);
    if (features_ready) {
        nova_wake_features_free(&features);
    }
    int internal_missing = internal_before -
        (int)heap_caps_get_free_size(MALLOC_CAP_INTERNAL | MALLOC_CAP_8BIT);
    int psram_missing = psram_before -
        (int)heap_caps_get_free_size(MALLOC_CAP_SPIRAM | MALLOC_CAP_8BIT);
    ESP_LOGI(tag, "wake selftest: memory returned internal=%d psram=%d",
             internal_missing, psram_missing);
    vTaskDelete(NULL);
}

void nova_wake_selftest_start(void)
{
    if (xTaskCreatePinnedToCore(selftest_task, "wake selftest", 8192, NULL, 4, NULL, 1) !=
        pdPASS) {
        ESP_LOGE(tag, "Cannot start wake selftest");
    }
}
