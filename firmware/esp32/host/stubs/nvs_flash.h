#ifndef HOST_NVS_FLASH_H
#define HOST_NVS_FLASH_H
#include "esp_err.h"
esp_err_t nvs_flash_init(void);
esp_err_t nvs_flash_init_partition(const char *);
esp_err_t nvs_flash_erase_partition(const char *);
#endif
