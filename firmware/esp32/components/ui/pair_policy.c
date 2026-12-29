#include "ui/pair_policy.h"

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
