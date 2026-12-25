#ifndef BOARD_SHARED_I2C_H
#define BOARD_SHARED_I2C_H
#include <stddef.h>
#include <stdint.h>
#include "esp_err.h"
esp_err_t shared_i2c_init(void);
esp_err_t shared_i2c_write(uint8_t device, const uint8_t *data, size_t length);
esp_err_t shared_i2c_write_read(uint8_t device, const uint8_t *write_data, size_t write_length,
                                uint8_t *read_data, size_t read_length, uint32_t timeout_ms);
#endif
