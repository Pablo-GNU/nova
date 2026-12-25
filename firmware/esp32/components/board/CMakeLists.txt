idf_component_register(SRCS "panel.c" "touch.c" INCLUDE_DIRS "." REQUIRES ui driver esp_driver_spi esp_driver_i2c esp_driver_gpio esp_psram)
