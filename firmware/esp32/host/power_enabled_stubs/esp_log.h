#pragma once
void test_log_error(const char *, ...);
void test_log_info(const char *, ...);
#define ESP_LOGE(tag, ...) test_log_error(__VA_ARGS__)
#define ESP_LOGI(tag, ...) test_log_info(__VA_ARGS__)
