idf_component_register(SRCS "mic_level.c" "panel.c" "touch.c" "shared_i2c.c" "audio.c" "audio_test.c" "store.c" "unlink.c" "identity_store.c" "renew_store.c" "identity.c" "pair_alloc.c" "crypto_lock.c" "pair_service.c" "nova_net.c" "renewal.c" "trust_service.c" "trust_cache.c" "nova_audio.c" "prelisten.c" "nova_service.c" "nova_service_power.c" "nova_service_turn.c" "turn_report.c" "nova_service_wants.c" "nova_quiet_sync.c" "speech_total.c" "wake_service.c" "clock.c" "wifi_values.c" "wifi.c"
    INCLUDE_DIRS "."
    REQUIRES power_policy ui driver esp_driver_spi esp_driver_i2c esp_driver_i2s esp_driver_gpio esp_psram nvs_flash esp_wifi esp_event esp_netif esp_timer wolfssl json nova wake lwip)
target_compile_options(${COMPONENT_LIB} PRIVATE -Werror)
if(NOVA_RENEW_NOW)
    target_compile_definitions(${COMPONENT_LIB} PRIVATE NOVA_RENEW_NOW=1)
endif()
