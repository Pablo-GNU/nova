idf_component_register(SRCS "main.c" INCLUDE_DIRS "." REQUIRES board ui nova esp_driver_gpio esp_psram esp_timer)
target_compile_options(${COMPONENT_LIB} PRIVATE -Werror)
