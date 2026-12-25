#include "touch.h"
#include "driver/gpio.h"
#include "driver/i2c.h"
#include "esp_check.h"
#include "freertos/FreeRTOS.h"
#include "freertos/task.h"

static unsigned points;
static int down;
static int last_x;
static int last_y;

static esp_err_t read_reg(uint16_t reg, uint8_t *data, size_t len, TickType_t timeout)
{
    uint8_t address[2] = {reg >> 8, reg};
    return i2c_master_write_read_device(I2C_NUM_0, 0x55, address, 2, data, len, timeout);
}

esp_err_t touch_init(void)
{
    i2c_config_t bus = {
        .mode = I2C_MODE_MASTER, .sda_io_num = 38, .scl_io_num = 39,
        .sda_pullup_en = GPIO_PULLUP_ENABLE, .scl_pullup_en = GPIO_PULLUP_ENABLE,
        .master.clk_speed = 100000
    };
    ESP_RETURN_ON_ERROR(i2c_param_config(I2C_NUM_0, &bus), "touch", "bus");
    ESP_RETURN_ON_ERROR(i2c_driver_install(I2C_NUM_0, bus.mode, 0, 0, 0), "touch", "driver");
    gpio_config_t reset = {.pin_bit_mask = 1ULL << 48, .mode = GPIO_MODE_OUTPUT};
    ESP_RETURN_ON_ERROR(gpio_config(&reset), "touch", "reset");
    ESP_RETURN_ON_ERROR(gpio_set_level(48, 0), "touch", "reset low");
    vTaskDelay(pdMS_TO_TICKS(100));
    ESP_RETURN_ON_ERROR(gpio_set_level(48, 1), "touch", "reset high");
    vTaskDelay(pdMS_TO_TICKS(100));
    gpio_config_t irq = {.pin_bit_mask = 1ULL << 47, .mode = GPIO_MODE_INPUT};
    ESP_RETURN_ON_ERROR(gpio_config(&irq), "touch", "irq");
    TickType_t start = xTaskGetTickCount();
    TickType_t limit = pdMS_TO_TICKS(1000);
    int ready = 0;
    while ((TickType_t)(xTaskGetTickCount() - start) < limit) {
        TickType_t remaining = limit - (TickType_t)(xTaskGetTickCount() - start);
        TickType_t timeout = remaining < pdMS_TO_TICKS(100) ? remaining : pdMS_TO_TICKS(100);
        uint8_t state = 0;
        if (read_reg(1, &state, 1, timeout) == ESP_OK && !(state & 15)) {
            ready = 1;
            break;
        }
        vTaskDelay(pdMS_TO_TICKS(10));
    }
    if (!ready) return ESP_ERR_TIMEOUT;
    uint8_t n = 0;
    ESP_RETURN_ON_ERROR(read_reg(9, &n, 1, pdMS_TO_TICKS(100)), "touch", "points");
    if (!n || n > 10) return ESP_ERR_INVALID_RESPONSE;
    points = n;
    return ESP_OK;
}

esp_err_t touch_poll(int *event, wifi_touch_phase *phase, int *x, int *y)
{
    uint8_t status = 0;
    uint8_t data[70];
    *event = 0;
    ESP_RETURN_ON_ERROR(read_reg(0x10, &status, 1, pdMS_TO_TICKS(100)), "touch", "status");
    if (!(status & 8)) return ESP_OK;
    ESP_RETURN_ON_ERROR(read_reg(0x14, data, points * 7, pdMS_TO_TICKS(100)), "touch", "data");
    int found = 0;
    for (unsigned i = 0; i < points; i++) {
        uint8_t *p = data + i * 7;
        if (!(p[0] & 0x80)) continue;
        int px = ((p[0] & 0x3f) << 8) | p[1];
        int py = ((p[2] & 0x3f) << 8) | p[3];
        if (px >= 320 || py >= 480) return ESP_ERR_INVALID_RESPONSE;
        last_x = px;
        last_y = py;
        found = 1;
        break;
    }
    if (found) {
        *phase = down ? WIFI_MOVE : WIFI_DOWN;
        *event = 1;
    } else if (down) {
        *phase = WIFI_UP;
        *event = 1;
    }
    down = found;
    *x = last_x;
    *y = last_y;
    return ESP_OK;
}
