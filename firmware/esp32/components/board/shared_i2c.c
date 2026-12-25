#include "shared_i2c.h"
#include "driver/gpio.h"
#include "driver/i2c.h"
#include "freertos/FreeRTOS.h"
#include "freertos/semphr.h"

static SemaphoreHandle_t bus_lock;

esp_err_t shared_i2c_init(void)
{
    if (bus_lock) return ESP_OK;
    SemaphoreHandle_t lock = xSemaphoreCreateMutex();
    if (!lock) return ESP_ERR_NO_MEM;
    i2c_config_t bus = {
        .mode = I2C_MODE_MASTER, .sda_io_num = 38, .scl_io_num = 39,
        .sda_pullup_en = GPIO_PULLUP_ENABLE, .scl_pullup_en = GPIO_PULLUP_ENABLE,
        .master.clk_speed = 100000
    };
    esp_err_t error = i2c_param_config(I2C_NUM_0, &bus);
    if (error == ESP_OK) error = i2c_driver_install(I2C_NUM_0, bus.mode, 0, 0, 0);
    if (error != ESP_OK) {
        vSemaphoreDelete(lock);
        return error;
    }
    bus_lock = lock;
    return ESP_OK;
}

esp_err_t shared_i2c_write(uint8_t device, const uint8_t *data, size_t length)
{
    if (!bus_lock) return ESP_ERR_INVALID_STATE;
    if (xSemaphoreTake(bus_lock, pdMS_TO_TICKS(150)) != pdTRUE) return ESP_ERR_TIMEOUT;
    esp_err_t error = i2c_master_write_to_device(I2C_NUM_0, device, data, length,
                                                 pdMS_TO_TICKS(100));
    xSemaphoreGive(bus_lock);
    return error;
}

esp_err_t shared_i2c_write_read(uint8_t device, const uint8_t *write_data, size_t write_length,
                                uint8_t *read_data, size_t read_length, uint32_t timeout_ms)
{
    if (!bus_lock) return ESP_ERR_INVALID_STATE;
    if (xSemaphoreTake(bus_lock, pdMS_TO_TICKS(150)) != pdTRUE) return ESP_ERR_TIMEOUT;
    esp_err_t error = i2c_master_write_read_device(I2C_NUM_0, device, write_data, write_length,
                                                   read_data, read_length,
                                                   pdMS_TO_TICKS(timeout_ms));
    xSemaphoreGive(bus_lock);
    return error;
}
