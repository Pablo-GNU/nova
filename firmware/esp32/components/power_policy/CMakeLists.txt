idf_component_register(SRCS "power_policy.c" "power_runtime.c" "power_board.c"
    INCLUDE_DIRS "include" REQUIRES esp_pm esp_wifi freertos esp_timer)
