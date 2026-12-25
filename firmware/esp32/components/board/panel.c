#include "panel.h"
#include <string.h>
#include "driver/gpio.h"
#include "driver/ledc.h"
#include "driver/spi_master.h"
#include "esp_heap_caps.h"
#include "esp_check.h"
#include "freertos/FreeRTOS.h"
#include "freertos/task.h"

typedef struct { uint8_t cmd, data[16], len; unsigned delay_ms; } init_cmd;
static const init_cmd init_table[] = {
    {0xF1, {0x00}, 1, 0},
    {0x60, {0x00, 0x00, 0x00}, 3, 0},
    {0x65, {0x80}, 1, 0},
    {0x79, {0x06}, 1, 0},
    {0x7B, {0x00, 0x08, 0x08}, 3, 0},
    {0x80, {0x55, 0x62, 0x2F, 0x17, 0xF0, 0x52, 0x70, 0xD2, 0x52, 0x62, 0xEA}, 11, 0},
    {0x81, {0x26, 0x52, 0x72, 0x27}, 4, 0},
    {0x84, {0x92, 0x25}, 2, 0},
    {0x87, {0x10, 0x10, 0x58, 0x00, 0x02, 0x3A}, 6, 0},
    {0x88, {0x00, 0x00, 0x2C, 0x10, 0x04, 0x00, 0x00, 0x00, 0x01, 0x01, 0x01, 0x01, 0x01,
        0x00, 0x06}, 15, 0},
    {0x89, {0x00, 0x00, 0x00}, 3, 0},
    {0x8A, {0x13, 0x00, 0x2C, 0x00, 0x00, 0x2C, 0x10, 0x10, 0x00, 0x3E, 0x19}, 11, 0},
    {0x8B, {0x15, 0xB1, 0xB1, 0x44, 0x96, 0x2C, 0x10, 0x97, 0x8E}, 9, 0},
    {0x8C, {0x1D, 0xB1, 0xB1, 0x44, 0x96, 0x2C, 0x10, 0x50, 0x0F, 0x01, 0xC5, 0x12, 0x09}, 13, 0},
    {0x8D, {0x0C}, 1, 0},
    {0x8E, {0x33, 0x01, 0x0C, 0x13, 0x01, 0x01}, 6, 0},
    {0xB3, {0x00, 0x30}, 2, 0},
    {0xF1, {0x00}, 1, 0},
    {0x71, {0xD0}, 1, 0},
    {0x66, {0x02, 0x3F}, 2,  0},
    {0xBE, {0x26, 0x00, 0x9D}, 3, 0},
    {0x70, {0x01, 0xA0, 0x11, 0x40, 0xE0, 0x00, 0x11, 0x69, 0x11, 0x00, 0x00, 0x1A}, 12, 0},
    {0x90, {0x04, 0x04, 0x55, 0x74, 0x00, 0x40, 0x43, 0x27, 0x27}, 9, 0},
    {0x91, {0x04, 0x04, 0x55, 0x75, 0x00, 0x40, 0x42, 0x27, 0x27}, 9, 0},
    {0x92, {0x04, 0x44, 0x55, 0xC0, 0x06, 0x00, 0x07, 0x05, 0x90, 0x27}, 10, 0},
    {0x93, {0x04, 0x43, 0x11, 0x00, 0x00, 0x00, 0x00, 0x05, 0x90, 0x27}, 10, 0},
    {0x94, {0x00, 0x00, 0x00, 0x00, 0x00, 0x00}, 6, 0},
    {0x95, {0x96, 0x16, 0x00, 0x00, 0xFF}, 5, 0},
    {0x96, {0x44, 0x53, 0x03, 0x12, 0x23, 0x24, 0x06, 0x05, 0x94, 0x27, 0x00, 0x44}, 12, 0},
    {0x97, {0x44, 0x53, 0x47, 0x56, 0x20, 0x20, 0x02, 0x01, 0x94, 0x27, 0x00, 0x44}, 12, 0},
    {0xBA, {0x55, 0x94, 0x2D, 0x94, 0x27}, 5, 0},
    {0x9A, {0x40, 0x00, 0x06, 0x00, 0x00, 0x00, 0x00}, 7, 0},
    {0x9B, {0x00, 0x00, 0x06, 0x00, 0x00, 0x00, 0x00}, 7, 0},
    {0x9C, {0x5C, 0x12, 0x00, 0x00, 0x10, 0x12, 0x00, 0x00, 0x10, 0x02, 0x00, 0x00, 0x00}, 13, 0},
    {0x9D, {0x8A, 0x51, 0x00, 0x00, 0x00, 0x80, 0x1E, 0x01}, 8, 0},
    {0x9E, {0x51, 0x00, 0x00, 0x00, 0x80, 0x1E, 0x01}, 7, 0},
    {0xB4, {0x1D, 0x1C, 0x1E, 0x0B, 0x14, 0x02, 0x13, 0x09, 0x1E, 0x00, 0x1E, 0x10}, 12, 0},
    {0xB5, {0x1D, 0x1C, 0x1E, 0x0A, 0x15, 0x03, 0x11, 0x08, 0x1E, 0x01, 0x1E, 0x12}, 12, 0},
    {0xB6, {0x77, 0x77, 0x00, 0x0A, 0xFF, 0x0A, 0xFF}, 7, 0},
    {0x86, {0xCD, 0x04, 0xB1, 0x02, 0x58, 0x12, 0x58, 0x0C, 0x13, 0x01, 0xA5, 0x00, 0xA5,
        0xA5}, 14, 0},
    {0xB7, {0x07, 0x0A, 0x0E, 0x06, 0x05, 0x03, 0x2B, 0x03, 0x03, 0x42, 0x07, 0x10, 0x10,
        0x2E, 0x3F, 0x0D}, 16, 0},
    {0xB8, {0x07, 0x0A, 0x0D, 0x05, 0x05, 0x02, 0x2B, 0x02, 0x03, 0x42, 0x06, 0x10, 0x0F,
        0x2E, 0x3F, 0x0D}, 16, 0},
    {0xB9, {0x23, 0x23}, 2, 0},
    {0xBF, {0x10, 0x14, 0x14, 0x0B, 0x0B, 0x0B}, 6, 0},
    {0xF2, {0x00}, 1, 0},
    {0x73, {0x04, 0xDA, 0x12, 0x54, 0x47}, 5, 0},
    {0x77, {0x6B, 0x5B, 0xFD, 0xC3, 0xC5}, 5, 0},
    {0x7A, {0x15, 0x27}, 2, 0},
    {0x7B, {0x04, 0x57}, 2, 0},
    {0x7E, {0x01, 0x0E}, 2, 0},
    {0xBF, {0x36}, 1, 0},
    {0xE3, {0x40, 0x40}, 2, 0},
    {0xF0, {0x00}, 1, 0},
    {0xD0, {0x00}, 1, 0},
    {0x2A, {0x00, 0x00, 0x01, 0x3F}, 4, 0},
    {0x2B, {0x00, 0x00, 0x01, 0xDF}, 4, 0},
    {0x21, {0x00}, 0, 0},
    {0x11, {0x00}, 0, 120},
    {0x29, {0x00}, 0, 0},
    {0x2C, {0x00}, 0, 0},
    {0x3A, {0x01}, 1, 0},
    {0x36, {0x00}, 1, 0},
    {0x35, {0x01}, 1, 20},
};

static spi_device_handle_t lcd;
static uint8_t *dma;
static bool first_image;

static esp_err_t command(uint8_t cmd, const void *data, size_t length)
{
    spi_transaction_ext_t t = {0};
    t.base.flags = SPI_TRANS_VARIABLE_CMD | SPI_TRANS_VARIABLE_ADDR;
    t.base.cmd = 0x02;
    t.base.addr = (uint32_t)cmd << 8;
    t.command_bits = 8;
    t.address_bits = 24;
    t.base.length = length * 8;
    t.base.tx_buffer = length ? data : NULL;
    return spi_device_polling_transmit(lcd, &t.base);
}

esp_err_t panel_init(void)
{
    gpio_config_t c = {.pin_bit_mask = 1ULL << 41, .mode = GPIO_MODE_OUTPUT};
    ESP_RETURN_ON_ERROR(gpio_config(&c), "panel", "backlight");
    ESP_RETURN_ON_ERROR(gpio_set_level(41, 0), "panel", "backlight off");
    ledc_timer_config_t timer = {
        .speed_mode = LEDC_LOW_SPEED_MODE,
        .duty_resolution = LEDC_TIMER_10_BIT,
        .timer_num = LEDC_TIMER_0,
        .freq_hz = 20000,
        .clk_cfg = LEDC_USE_XTAL_CLK,
    };
    ESP_RETURN_ON_ERROR(ledc_timer_config(&timer), "panel", "backlight timer");
    ledc_channel_config_t channel = {
        .gpio_num = 41,
        .speed_mode = LEDC_LOW_SPEED_MODE,
        .channel = LEDC_CHANNEL_0,
        .timer_sel = LEDC_TIMER_0,
        .duty = 0,
    };
    ESP_RETURN_ON_ERROR(ledc_channel_config(&channel), "panel", "backlight channel");
    ESP_RETURN_ON_ERROR(panel_backlight(0), "panel", "backlight off");
    first_image = false;
    spi_bus_config_t b = {
        .data0_io_num = 11, .data1_io_num = 13, .data2_io_num = 14,
        .data3_io_num = 9, .sclk_io_num = 12, .max_transfer_sz = 2560,
        .flags = SPICOMMON_BUSFLAG_MASTER | SPICOMMON_BUSFLAG_QUAD
    };
    ESP_RETURN_ON_ERROR(spi_bus_initialize(SPI2_HOST, &b, SPI_DMA_CH_AUTO), "panel", "bus");
    spi_device_interface_config_t d = {
        .clock_speed_hz = 40000000, .mode = 0, .spics_io_num = 10,
        .queue_size = 1, .flags = SPI_DEVICE_HALFDUPLEX
    };
    ESP_RETURN_ON_ERROR(spi_bus_add_device(SPI2_HOST, &d, &lcd), "panel", "device");
    dma = heap_caps_malloc(2560, MALLOC_CAP_INTERNAL | MALLOC_CAP_DMA);
    if (!dma) return ESP_ERR_NO_MEM;
    for (size_t i = 0; i < sizeof init_table / sizeof init_table[0]; i++) {
        ESP_RETURN_ON_ERROR(command(init_table[i].cmd, init_table[i].data,
                                    init_table[i].len), "panel", "init");
        if (init_table[i].delay_ms) vTaskDelay(pdMS_TO_TICKS(init_table[i].delay_ms));
    }
    return ESP_OK;
}

esp_err_t panel_backlight(unsigned percent)
{
    if (percent > 100) {
        return ESP_ERR_INVALID_ARG;
    }
    if (percent == 0) {
        return ledc_stop(LEDC_LOW_SPEED_MODE, LEDC_CHANNEL_0, 0);
    }
    uint32_t duty = (percent * percent * 1023U + 5000U) / 10000U;
    if (duty == 0) {
        duty = 1;
    }
    ESP_RETURN_ON_ERROR(ledc_set_duty(LEDC_LOW_SPEED_MODE, LEDC_CHANNEL_0, duty),
                        "panel", "backlight duty");
    return ledc_update_duty(LEDC_LOW_SPEED_MODE, LEDC_CHANNEL_0);
}

esp_err_t panel_sleep(int on)
{
    if (!lcd) {
        return ESP_ERR_INVALID_STATE;
    }
    if (on) {
        ESP_RETURN_ON_ERROR(command(0x28, NULL, 0), "panel", "display off");
        return command(0x10, NULL, 0);
    }
    ESP_RETURN_ON_ERROR(command(0x11, NULL, 0), "panel", "sleep out");
    vTaskDelay(pdMS_TO_TICKS(120) + 1);
    return command(0x29, NULL, 0);
}

esp_err_t panel_flush(ui_canvas *canvas)
{
    if (!canvas || !canvas->pixels || !dma) return ESP_ERR_INVALID_STATE;
    if (canvas->dirty_count <= 0) return ESP_OK;
    int first = canvas->dirty_start & ~3;
    int end = (canvas->dirty_start + canvas->dirty_count + 3) & ~3;
    if (first < 0 || end > 480) return ESP_ERR_INVALID_ARG;
    for (int row = first; row < end; row += 4) {
        const uint8_t col[4] = {0, 0, 1, 0x3f};
        uint8_t pos[4] = {row >> 8, row, (row + 3) >> 8, row + 3};
        for (int y = 0; y < 4; y++) {
            for (int x = 0; x < 320; x++) {
                uint16_t pixel = canvas->pixels[(row + y) * canvas->stride + x];
                size_t index = (size_t)(y * 320 + x) * 2;
                dma[index] = pixel >> 8;
                dma[index + 1] = pixel;
            }
        }
        ESP_RETURN_ON_ERROR(command(0x2a, col, 4), "panel", "columns");
        ESP_RETURN_ON_ERROR(command(0x2b, pos, 4), "panel", "rows");
        spi_transaction_ext_t t = {0};
        t.base.flags = SPI_TRANS_MODE_QIO | SPI_TRANS_VARIABLE_CMD | SPI_TRANS_VARIABLE_ADDR;
        t.base.cmd = 0x32;
        t.base.addr = 0x3c00;
        t.command_bits = 8;
        t.address_bits = 24;
        t.base.length = 2560 * 8;
        t.base.tx_buffer = dma;
        ESP_RETURN_ON_ERROR(spi_device_polling_transmit(lcd, &t.base), "panel", "flush");
    }
    canvas->dirty_count = 0;
    if (!first_image) {
        ESP_RETURN_ON_ERROR(panel_backlight(100), "panel", "backlight on");
        first_image = true;
    }
    return ESP_OK;
}
