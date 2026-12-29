#include "ui/pair_policy.h"
#include <stdio.h>

int pair_device_name(char *out, size_t size, uint8_t mac4, uint8_t mac5, const char *fingerprint)
{
    char suffix[5];
    size_t count = 0;
    if (!out || !fingerprint || size < 15) return 0;
    while (*fingerprint && count < 4) {
        char c = *fingerprint++;
        if (c >= 'A' && c <= 'F') c += 'a' - 'A';
        if ((c >= '0' && c <= '9') || (c >= 'a' && c <= 'f')) suffix[count++] = c;
    }
    if (count < 4) return 0;
    suffix[4] = '\0';
    return snprintf(out, size, "nova-%02x%02x-%s", mac4, mac5, suffix) == 14;
}

pair_load_decision pair_policy_load(int key, int bound)
{
    if (key == 1 && (bound == 0 || bound == -3)) return PAIR_FINISH_UNLINK;
    if (key == 1 && bound == 1) return PAIR_CREATE_KEY;
    if (key == 0 && bound == 1) return PAIR_START;
    if (key == 0 && bound == 0) return PAIR_ALREADY_BOUND;
    return PAIR_STORAGE_ERROR;
}

pair_outcome pair_policy_result(int result, int bound)
{
    if (bound) return PAIR_OUT_LISTEN;
    switch (result) {
    case 0:
    case -7:
        return PAIR_OUT_PAIRED;
    case -1:
    case -2:
    case -3:
    case -4:
    case -6:
        return PAIR_OUT_LISTEN;
    case -5:
        return PAIR_OUT_STORAGE;
    default:
        return PAIR_OUT_RESOURCE;
    }
}
