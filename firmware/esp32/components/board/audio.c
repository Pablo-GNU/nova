#include "audio.h"
#include <stdatomic.h>
#include <stdlib.h>
#include <string.h>
#include "driver/gpio.h"
#include "driver/i2s_std.h"
#include "esp_heap_caps.h"
#include "esp_log.h"
#include "esp_timer.h"
#include "freertos/FreeRTOS.h"
#include "freertos/queue.h"
#include "freertos/semphr.h"
#include "freertos/task.h"
#include "shared_i2c.h"
#include "prelisten.h"
#include "ui/audio_buf.h"
#include "ui/audio_io_policy.h"

#define CAPTURE_CAPACITY 65536u
#define PREROLL_CAPACITY 24000u
#define PLAY_CAPACITY 65536u
/* Four 5 ms descriptors bound the queued tail during cancellation. */
#define AUDIO_BLOCK 80u
#define PLAY_PREBUFFER 3200u
#define DMA_DRAIN_US 25000LL
#define CANCEL_GUARD_US 45000u
#define CODEC_ADDRESS 0x18

typedef enum { AUDIO_CAPTURE_START, AUDIO_CAPTURE_PRELISTEN, AUDIO_CAPTURE_STOP, AUDIO_PLAY_BEGIN,
               AUDIO_PLAY_CANCEL } audio_command;

typedef struct {
    audio_command command;
    uint32_t id;
} audio_request;

static audio_ring capture_ring;
static prelisten_ring preroll;
static audio_ring play_ring;
static audio_playback playback;
static int16_t *capture_storage;
static int16_t *preroll_storage;
static int16_t *play_storage;
static QueueHandle_t commands;
static SemaphoreHandle_t ready_signal;
static SemaphoreHandle_t command_signal;
static SemaphoreHandle_t command_lock;
static SemaphoreHandle_t command_state_lock;
static esp_timer_handle_t cancel_timer;
static _Atomic int cancel_armed;
static _Atomic int ready;
static _Atomic int capturing;
static _Atomic int preroll_enabled;
static atomic_uint preroll_generation;
static unsigned preroll_seen_generation;
static atomic_uint capture_preroll;
static atomic_uint preroll_copy_samples;
static atomic_uint preroll_copy_us;
static _Atomic int playing;
static atomic_uint play_played;
static _Atomic int play_result = AUDIO_PLAY_FINISHED;
static _Atomic int capture_failed;
static _Atomic uint32_t io_retries;
static _Atomic int cancel_requested;
static _Atomic unsigned volume = 70;
static _Atomic unsigned level;
static _Atomic(void (*)(void *, const int16_t *, size_t)) audio_tap;
static _Atomic(void *) audio_tap_context;
static esp_err_t initialization_result;
static esp_err_t command_result;
static uint32_t request_id;
static uint32_t active_id;
static int request_pending;
static int request_complete;
static int64_t request_deadline;

typedef struct {
    i2s_chan_handle_t tx;
    i2s_chan_handle_t rx;
    int tx_enabled;
    int rx_enabled;
    int amp_on;
    unsigned discard;
    int64_t drain_at;
    int cancel_fade;
    int16_t last_sample;
} audio_device;

static void cancel_guard(void *arg)
{
    (void)arg;
    if (atomic_exchange(&cancel_armed, 0)) (void)gpio_set_level(1, 1);
}

static void cancel_guard_stop(void)
{
    atomic_store(&cancel_armed, 0);
    (void)esp_timer_stop(cancel_timer);
}

static esp_err_t codec_write(uint8_t reg, uint8_t value)
{
    const uint8_t bytes[] = {reg, value};
    return shared_i2c_write(CODEC_ADDRESS, bytes, sizeof bytes);
}

static esp_err_t codec_init(void)
{
    static const uint8_t registers[][2] = {
        {0x00, 0x00}, {0x00, 0x80}, {0x01, 0x3f}, {0x02, 0x00}, {0x03, 0x10},
        {0x04, 0x10}, {0x05, 0x00}, {0x06, 0x03}, {0x07, 0x00}, {0x08, 0xff},
        {0x09, 0x0c}, {0x0a, 0x0c}, {0x0d, 0x01}, {0x0e, 0x02}, {0x12, 0x00},
        {0x13, 0x10}, {0x1c, 0x6a}, {0x37, 0x08}, {0x17, 0xc8}, {0x14, 0x1a},
        {0x16, 0x05}, {0x32, 0xb3}
    };
    esp_err_t error = codec_write(0x00, 0x1f);
    if (error != ESP_OK) return error;
    vTaskDelay(pdMS_TO_TICKS(20));
    for (size_t i = 0; i < sizeof registers / sizeof registers[0]; i++) {
        error = codec_write(registers[i][0], registers[i][1]);
        if (error != ESP_OK) return error;
    }
    return ESP_OK;
}

static esp_err_t open_device(audio_device *device)
{
    esp_err_t error = gpio_set_level(1, 1);
    if (error != ESP_OK) return error;
    i2s_chan_config_t channel = I2S_CHANNEL_DEFAULT_CONFIG(I2S_NUM_0, I2S_ROLE_MASTER);
    channel.auto_clear = true;
    channel.dma_desc_num = 4;
    channel.dma_frame_num = AUDIO_BLOCK;
    error = i2s_new_channel(&channel, &device->tx, &device->rx);
    if (error != ESP_OK) return error;
    i2s_std_config_t config = {
        .clk_cfg = I2S_STD_CLK_DEFAULT_CONFIG(AUDIO_RATE),
        .slot_cfg = I2S_STD_PHILIPS_SLOT_DEFAULT_CONFIG(I2S_DATA_BIT_WIDTH_16BIT,
                                                        I2S_SLOT_MODE_STEREO),
        .gpio_cfg = {.mclk = 17, .bclk = 18, .ws = 21, .dout = 15, .din = 16}
    };
    error = i2s_channel_init_std_mode(device->tx, &config);
    if (error == ESP_OK) error = i2s_channel_init_std_mode(device->rx, &config);
    if (error == ESP_OK) error = i2s_channel_enable(device->tx);
    if (error != ESP_OK) return error;
    device->tx_enabled = 1;
    error = codec_init();
    if (error == ESP_OK) error = i2s_channel_enable(device->rx);
    if (error == ESP_OK) device->rx_enabled = 1;
    return error;
}

static void close_device(audio_device *device)
{
    (void)gpio_set_level(1, 1);
    if (device->rx_enabled) (void)i2s_channel_disable(device->rx);
    if (device->tx_enabled) (void)i2s_channel_disable(device->tx);
    if (device->rx) (void)i2s_del_channel(device->rx);
    if (device->tx) (void)i2s_del_channel(device->tx);
}

static void sync_preroll_gate(void)
{
    unsigned generation = atomic_load(&preroll_generation);
    if (generation != preroll_seen_generation || !atomic_load(&preroll_enabled)) {
        if (preroll.count) {
            prelisten_ring_clear(&preroll);
        }
        preroll_seen_generation = generation;
    }
}

static esp_err_t process_command(audio_device *device, audio_command command)
{
    if (command == AUDIO_CAPTURE_START || command == AUDIO_CAPTURE_PRELISTEN) {
        atomic_store(&capturing, 0);
        if (!audio_ring_init(&capture_ring, capture_storage, CAPTURE_CAPACITY)) {
            return ESP_ERR_INVALID_STATE;
        }
        sync_preroll_gate();
        int64_t copy_started = esp_timer_get_time();
        size_t copied = 0;
        if (command == AUDIO_CAPTURE_PRELISTEN && preroll.count) {
            size_t first = preroll.capacity - preroll.start;
            if (first > preroll.count) {
                first = preroll.count;
            }
            copied = audio_ring_write(&capture_ring, preroll.samples + preroll.start, first);
            copied += audio_ring_write(&capture_ring, preroll.samples, preroll.count - first);
        }
        prelisten_ring_clear(&preroll);
        int64_t elapsed = esp_timer_get_time() - copy_started;
        uint32_t elapsed_us = elapsed > UINT32_MAX ? UINT32_MAX : (uint32_t)elapsed;
        if (command == AUDIO_CAPTURE_PRELISTEN) {
            atomic_store(&preroll_copy_samples, (unsigned)copied);
            atomic_store(&preroll_copy_us, elapsed_us);
        }
        if (!prelisten_copy_ok(copied, elapsed_us)) {
            atomic_store(&capture_preroll, 0);
            return ESP_ERR_TIMEOUT;
        }
        atomic_store(&capture_preroll, (unsigned)copied);
        device->discard = command == AUDIO_CAPTURE_START ? 20 : 0;
        atomic_store(&capture_failed, 0);
        atomic_store(&level, 0);
        atomic_store(&capturing, 1);
    } else if (command == AUDIO_CAPTURE_STOP) {
        atomic_store(&capturing, 0);
        atomic_store(&capture_preroll, 0);
        prelisten_ring_clear(&preroll);
        atomic_store(&level, 0);
    } else if (command == AUDIO_PLAY_BEGIN) {
        if (atomic_load(&playing) || device->cancel_fade || atomic_load(&cancel_armed)) {
            return ESP_ERR_INVALID_STATE;
        }
        if (!audio_ring_init(&play_ring, play_storage, PLAY_CAPACITY)) return ESP_ERR_INVALID_STATE;
        audio_playback_init(&playback, &play_ring, PLAY_PREBUFFER);
        atomic_store(&play_played, 0);
        atomic_store(&play_result, AUDIO_PLAY_PENDING);
        device->drain_at = 0;
        atomic_store(&playing, 1);
    } else if (command == AUDIO_PLAY_CANCEL) {
        if (atomic_load(&play_result) != AUDIO_PLAY_PENDING) {
            cancel_guard_stop();
            return ESP_ERR_INVALID_STATE;
        }
        atomic_store(&playing, 0);
        device->drain_at = 0;
        if (device->amp_on) {
            device->cancel_fade = 1;
        } else {
            cancel_guard_stop();
            atomic_store(&play_result, AUDIO_PLAY_CANCELLED);
        }
    }
    return ESP_OK;
}

static void handle_commands(audio_device *device)
{
    if (atomic_exchange(&cancel_requested, 0)) {
        (void)process_command(device, AUDIO_PLAY_CANCEL);
        return;
    }
    audio_request request;
    if (xQueueReceive(commands, &request, 0) != pdTRUE) return;
    xSemaphoreTake(command_state_lock, portMAX_DELAY);
    if (request_pending && request.id == active_id && esp_timer_get_time() < request_deadline) {
        command_result = atomic_load(&ready) ? process_command(device, request.command)
                                             : ESP_ERR_INVALID_STATE;
        request_pending = 0;
        request_complete = 1;
        xSemaphoreGive(command_signal);
    }
    xSemaphoreGive(command_state_lock);
}

static esp_err_t transfer_block(i2s_chan_handle_t channel, void *buffer, int write,
                                audio_io_policy *policy)
{
    size_t offset = 0;
    const size_t total = AUDIO_BLOCK * 4;
    while (offset < total) {
        size_t bytes = 0;
        uint8_t *next = (uint8_t *)buffer + offset;
        esp_err_t error = write ? i2s_channel_write(channel, next, total - offset, &bytes, 10)
                                : i2s_channel_read(channel, next, total - offset, &bytes, 10);
        if (!audio_io_advance(&offset, total, bytes)) return ESP_ERR_INVALID_SIZE;
        if (error != ESP_OK || offset < total) {
            atomic_fetch_add(&io_retries, 1);
            audio_io_decision decision = audio_io_transfer(policy,
                                      (uint64_t)esp_timer_get_time() / 1000, 0);
            if (decision == AUDIO_IO_REOPEN) return ESP_ERR_TIMEOUT;
            if (!bytes) vTaskDelay(1);
        }
    }
    (void)audio_io_transfer(policy, (uint64_t)esp_timer_get_time() / 1000, 1);
    return ESP_OK;
}

void audio_set_tap(void (*tap)(void *context, const int16_t *mono, size_t count),
                   void *context)
{
    atomic_store(&audio_tap_context, context);
    atomic_store(&audio_tap, tap);
}

static esp_err_t capture_block(audio_device *device, int16_t *stereo, int16_t *mono,
                               audio_io_policy *policy)
{
    esp_err_t error = transfer_block(device->rx, stereo, 0, policy);
    if (error != ESP_OK) return error;
    void (*tap)(void *, const int16_t *, size_t) = atomic_load(&audio_tap);
    if (tap) {
        audio_stereo_to_mono(mono, stereo, AUDIO_BLOCK);
        tap(atomic_load(&audio_tap_context), mono, AUDIO_BLOCK);
    }
    sync_preroll_gate();
    if (!atomic_load(&capturing)) {
        if (atomic_load(&preroll_enabled) && preroll.capacity) {
            if (!tap) {
                audio_stereo_to_mono(mono, stereo, AUDIO_BLOCK);
            }
            prelisten_ring_write(&preroll, mono, AUDIO_BLOCK);
        }
        return ESP_OK;
    }
    if (device->discard) {
        device->discard--;
        return ESP_OK;
    }
    if (!tap) {
        audio_stereo_to_mono(mono, stereo, AUDIO_BLOCK);
    }
    atomic_store(&level, audio_meter(mono, AUDIO_BLOCK, NULL, NULL));
    (void)audio_ring_write(&capture_ring, mono, AUDIO_BLOCK);
    return ESP_OK;
}

static esp_err_t playback_block(audio_device *device, int16_t *mono, int16_t *stereo,
                                audio_io_policy *policy)
{
    size_t rendered = 0;
    memset(mono, 0, AUDIO_BLOCK * sizeof *mono);
    if (device->cancel_fade == 1) {
        for (size_t i = 0; i < AUDIO_BLOCK; i++) {
            int32_t scale = (int32_t)(AUDIO_BLOCK - i - 1);
            mono[i] = (int16_t)((int32_t)device->last_sample * scale / (int32_t)AUDIO_BLOCK);
        }
    } else if (atomic_load(&playing) && !device->drain_at) {
        rendered = audio_playback_render(&playback, mono, AUDIO_BLOCK);
        if (playback.started && !device->amp_on && !atomic_load(&cancel_requested) &&
            !atomic_load(&cancel_armed)) {
            esp_err_t error = gpio_set_level(1, 0);
            if (error != ESP_OK) return error;
            device->amp_on = 1;
        }
        unsigned current_volume = atomic_load(&volume);
        for (size_t i = 0; i < AUDIO_BLOCK; i++) {
            mono[i] = audio_gain_volume(mono[i], current_volume);
        }
    }
    device->last_sample = mono[AUDIO_BLOCK - 1];
    audio_mono_to_stereo(stereo, mono, AUDIO_BLOCK);
    esp_err_t error = transfer_block(device->tx, stereo, 1, policy);
    if (error != ESP_OK) return error;
    atomic_fetch_add(&play_played, (unsigned)rendered);
    if (device->cancel_fade == 1) {
        device->cancel_fade = 2;
        device->drain_at = esp_timer_get_time() + DMA_DRAIN_US;
    }
    if (atomic_load(&playing) && !device->drain_at && audio_playback_drained(&playback)) {
        device->drain_at = esp_timer_get_time() + DMA_DRAIN_US;
    }
    if (device->drain_at && esp_timer_get_time() >= device->drain_at) {
        error = gpio_set_level(1, 1);
        if (error != ESP_OK) return error;
        device->amp_on = 0;
        int cancelled = device->cancel_fade;
        if (cancelled) cancel_guard_stop();
        device->cancel_fade = 0;
        device->drain_at = 0;
        atomic_store(&playing, 0);
        atomic_store(&play_result, cancelled ? AUDIO_PLAY_CANCELLED : AUDIO_PLAY_FINISHED);
    }
    return error;
}

static void audio_task(void *arg)
{
    (void)arg;
    audio_io_policy retry;
    audio_io_init(&retry);
    int first = 1;
    int16_t input[AUDIO_BLOCK * 2];
    int16_t output[AUDIO_BLOCK * 2];
    int16_t mono[AUDIO_BLOCK];
    for (;;) {
        audio_device device = {0};
        esp_err_t error = open_device(&device);
        if (error == ESP_OK) atomic_store(&ready, 1);
        if (first) {
            initialization_result = error;
            xSemaphoreGive(ready_signal);
            first = 0;
        }
        if (error == ESP_OK) {
            audio_io_policy rx;
            audio_io_policy tx;
            audio_io_init(&rx);
            audio_io_init(&tx);
            int stable = 0;
            int64_t opened_at = esp_timer_get_time();
            for (;;) {
                handle_commands(&device);
                error = capture_block(&device, input, mono, &rx);
                if (error == ESP_OK) error = playback_block(&device, mono, output, &tx);
                if (error != ESP_OK) break;
                if (!stable && esp_timer_get_time() - opened_at >= 1000000) {
                    audio_io_opened(&retry);
                    stable = 1;
                }
            }
        }
        xSemaphoreTake(command_state_lock, portMAX_DELAY);
        atomic_store(&ready, 0);
        atomic_store(&cancel_requested, 0);
        xSemaphoreGive(command_state_lock);
        if (atomic_load(&capturing)) atomic_store(&capture_failed, 1);
        if (atomic_load(&play_result) == AUDIO_PLAY_PENDING) {
            atomic_store(&play_result, AUDIO_PLAY_FAILED);
        }
        atomic_store(&playing, 0);
        atomic_store(&capturing, 0);
        atomic_store(&capture_preroll, 0);
        prelisten_ring_clear(&preroll);
        atomic_store(&level, 0);
        cancel_guard_stop();
        close_device(&device);
        uint32_t delay = audio_io_backoff(&retry);
        ESP_LOGW("audio", "Audio unavailable: %s; retry in %u ms", esp_err_to_name(error),
                 (unsigned)delay);
        vTaskDelay(pdMS_TO_TICKS(delay));
    }
}

static void release_resources(void)
{
    free(capture_storage);
    free(preroll_storage);
    free(play_storage);
    capture_storage = NULL;
    preroll_storage = NULL;
    play_storage = NULL;
    if (commands) vQueueDelete(commands);
    if (ready_signal) vSemaphoreDelete(ready_signal);
    if (command_signal) vSemaphoreDelete(command_signal);
    if (command_lock) vSemaphoreDelete(command_lock);
    if (command_state_lock) vSemaphoreDelete(command_state_lock);
    if (cancel_timer) (void)esp_timer_delete(cancel_timer);
    cancel_timer = NULL;
    commands = NULL;
    ready_signal = NULL;
    command_signal = NULL;
    command_lock = NULL;
    command_state_lock = NULL;
}

esp_err_t audio_init(void)
{
    capture_storage = heap_caps_malloc(CAPTURE_CAPACITY * sizeof *capture_storage,
                                       MALLOC_CAP_SPIRAM | MALLOC_CAP_8BIT);
    play_storage = heap_caps_malloc(PLAY_CAPACITY * sizeof *play_storage,
                                    MALLOC_CAP_SPIRAM | MALLOC_CAP_8BIT);
    preroll_storage = heap_caps_malloc(PREROLL_CAPACITY * sizeof *preroll_storage,
                                       MALLOC_CAP_SPIRAM | MALLOC_CAP_8BIT);
    commands = xQueueCreate(4, sizeof(audio_request));
    ready_signal = xSemaphoreCreateBinary();
    command_signal = xSemaphoreCreateBinary();
    command_lock = xSemaphoreCreateMutex();
    command_state_lock = xSemaphoreCreateMutex();
    if (!capture_storage || !play_storage || !commands || !ready_signal || !command_signal ||
        !command_lock || !command_state_lock) {
        release_resources();
        return ESP_ERR_NO_MEM;
    }
    esp_timer_create_args_t timer_args = {.callback = cancel_guard, .name = "audio-cancel"};
    if (esp_timer_create(&timer_args, &cancel_timer) != ESP_OK) {
        release_resources();
        return ESP_ERR_NO_MEM;
    }
    prelisten_ring_init(&preroll, preroll_storage, preroll_storage ? PREROLL_CAPACITY : 0);
    if (!audio_ring_init(&capture_ring, capture_storage, CAPTURE_CAPACITY) ||
        !audio_ring_init(&play_ring, play_storage, PLAY_CAPACITY)) {
        release_resources();
        return ESP_ERR_INVALID_STATE;
    }
    if (xTaskCreate(audio_task, "audio", 8192, NULL, 6, NULL) != pdPASS) {
        release_resources();
        return ESP_ERR_NO_MEM;
    }
    if (xSemaphoreTake(ready_signal, pdMS_TO_TICKS(6000)) != pdTRUE) return ESP_ERR_TIMEOUT;
    return initialization_result;
}

int audio_is_ready(void)
{
    return atomic_load(&ready);
}

static esp_err_t send_command(audio_command command)
{
    if (!atomic_load(&ready)) return ESP_ERR_INVALID_STATE;
    if (xSemaphoreTake(command_lock, pdMS_TO_TICKS(100)) != pdTRUE) return ESP_ERR_TIMEOUT;
    xSemaphoreTake(command_state_lock, portMAX_DELAY);
    (void)xSemaphoreTake(command_signal, 0);
    request_id++;
    if (!request_id) request_id++;
    active_id = request_id;
    request_pending = 1;
    request_complete = 0;
    request_deadline = esp_timer_get_time() + 250000;
    audio_request request = {command, active_id};
    xSemaphoreGive(command_state_lock);
    if (xQueueSend(commands, &request, pdMS_TO_TICKS(100)) == pdTRUE) {
        (void)xSemaphoreTake(command_signal, pdMS_TO_TICKS(250));
    }
    xSemaphoreTake(command_state_lock, portMAX_DELAY);
    esp_err_t result = request_complete ? command_result : ESP_ERR_TIMEOUT;
    request_pending = 0;
    xSemaphoreGive(command_state_lock);
    xSemaphoreGive(command_lock);
    return result;
}

void audio_preroll_enable(int on)
{
    int enabled = !!on;
    if (atomic_exchange(&preroll_enabled, enabled) && !enabled) {
        atomic_fetch_add(&preroll_generation, 1);
    }
}

size_t audio_capture_preroll(void)
{
    return atomic_load(&capture_preroll);
}

void audio_preroll_stats(unsigned *samples, unsigned *copy_us)
{
    *samples = atomic_load(&preroll_copy_samples);
    *copy_us = atomic_load(&preroll_copy_us);
}

esp_err_t audio_capture_start(void)
{
    return send_command(AUDIO_CAPTURE_START);
}

esp_err_t audio_capture_prelisten(void)
{
    atomic_store(&preroll_copy_samples, 0);
    atomic_store(&preroll_copy_us, 0);
    return send_command(AUDIO_CAPTURE_PRELISTEN);
}

esp_err_t audio_capture_stop(void)
{
    return send_command(AUDIO_CAPTURE_STOP);
}

int audio_capture_failed(void)
{
    return atomic_load(&capture_failed);
}

size_t audio_capture_read(int16_t *samples, size_t count, uint32_t timeout_ms)
{
    if (!samples || !atomic_load(&ready)) return 0;
    int64_t deadline = esp_timer_get_time() + (int64_t)timeout_ms * 1000;
    size_t read = 0;
    while (read < count) {
        read += audio_ring_read(&capture_ring, samples + read, count - read);
        if (read == count || !atomic_load(&ready) || esp_timer_get_time() >= deadline) break;
        vTaskDelay(pdMS_TO_TICKS(5) ? pdMS_TO_TICKS(5) : 1);
    }
    return read;
}

esp_err_t audio_play_begin(void)
{
    return send_command(AUDIO_PLAY_BEGIN);
}

size_t audio_play_write(const int16_t *samples, size_t count)
{
    if (!samples || !atomic_load(&ready) || !atomic_load(&playing) ||
        atomic_load(&playback.ended)) return 0;
    return audio_ring_write(&play_ring, samples, count);
}

void audio_play_end(void)
{
    if (atomic_load(&playing)) audio_playback_end(&playback);
}

esp_err_t audio_play_cancel(void)
{
    if (!command_state_lock) return ESP_ERR_INVALID_STATE;
    xSemaphoreTake(command_state_lock, portMAX_DELAY);
    if (!atomic_load(&ready) || atomic_load(&play_result) != AUDIO_PLAY_PENDING) {
        xSemaphoreGive(command_state_lock);
        return ESP_ERR_INVALID_STATE;
    }
    esp_err_t error = ESP_OK;
    if (!atomic_exchange(&cancel_armed, 1)) {
        error = esp_timer_start_once(cancel_timer, CANCEL_GUARD_US);
        if (error != ESP_OK) {
            atomic_store(&cancel_armed, 0);
            (void)gpio_set_level(1, 1);
        }
    }
    atomic_store(&cancel_requested, 1);
    xSemaphoreGive(command_state_lock);
    return error;
}

uint32_t audio_play_played(void)
{
    return atomic_load(&play_played);
}

audio_play_result audio_play_done(void)
{
    return (audio_play_result)atomic_load(&play_result);
}

void audio_set_volume(unsigned value)
{
    atomic_store(&volume, value > 100 ? 100 : value);
}

unsigned audio_level(void)
{
    return atomic_load(&level);
}

audio_stats audio_get_stats(void)
{
    return (audio_stats){audio_ring_overflow(&capture_ring), audio_ring_overflow(&play_ring),
                         audio_playback_underruns(&playback), atomic_load(&io_retries)};
}
