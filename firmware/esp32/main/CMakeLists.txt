idf_component_register(SRCS "main.c" "../components/ui/date_text.c" "../components/ui/comic_status.c" INCLUDE_DIRS "." REQUIRES board ui nova esp_driver_gpio esp_psram esp_timer)
target_compile_options(${COMPONENT_LIB} PRIVATE -Werror)
target_link_options(${COMPONENT_LIB} INTERFACE "-Wl,-u,date_text_format")
