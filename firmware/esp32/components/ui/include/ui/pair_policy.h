#ifndef UI_PAIR_POLICY_H
#define UI_PAIR_POLICY_H
#include <stddef.h>
#include <stdint.h>
int pair_device_name(char *out, size_t size, uint8_t mac4, uint8_t mac5, const char *fingerprint);
typedef enum { PAIR_CREATE_KEY, PAIR_START, PAIR_ALREADY_BOUND, PAIR_STORAGE_ERROR,
               PAIR_FINISH_UNLINK }
    pair_load_decision;
typedef enum { PAIR_OUT_PAIRED, PAIR_OUT_LISTEN, PAIR_OUT_STORAGE, PAIR_OUT_RESOURCE }
    pair_outcome;
pair_load_decision pair_policy_load(int key_result, int bound_result);
pair_outcome pair_policy_result(int result, int bound);
#endif
