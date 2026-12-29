#include "ui/pair_policy.h"
#include <assert.h>
#include <stdio.h>
#include <string.h>
int main(void)
{
    static const struct { int key, bound; pair_load_decision expected; } cases[] = {
        {1, 1, PAIR_CREATE_KEY}, {0, 1, PAIR_START}, {0, 0, PAIR_ALREADY_BOUND},
        {1, 0, PAIR_FINISH_UNLINK}, {1, -3, PAIR_FINISH_UNLINK},
        {-1, 1, PAIR_STORAGE_ERROR},
        {1, -1, PAIR_STORAGE_ERROR}, {0, -1, PAIR_STORAGE_ERROR},
        {-1, 0, PAIR_STORAGE_ERROR}, {-1, -1, PAIR_STORAGE_ERROR}
    };
    for (size_t i = 0; i < sizeof cases / sizeof cases[0]; i++) {
        assert(pair_policy_load(cases[i].key, cases[i].bound) == cases[i].expected);
    }
    static const struct { int value; pair_outcome expected; } outcomes[] = {
        {0, PAIR_OUT_PAIRED}, {-7, PAIR_OUT_PAIRED}, {-1, PAIR_OUT_LISTEN},
        {-2, PAIR_OUT_LISTEN}, {-3, PAIR_OUT_LISTEN}, {-4, PAIR_OUT_LISTEN},
        {-6, PAIR_OUT_LISTEN}, {-5, PAIR_OUT_STORAGE}, {-8, PAIR_OUT_RESOURCE}
    };
    for (size_t i = 0; i < sizeof outcomes / sizeof outcomes[0]; i++) {
        assert(pair_policy_result(outcomes[i].value, 0) == outcomes[i].expected);
        assert(pair_policy_result(outcomes[i].value, 1) == PAIR_OUT_LISTEN);
    }
    char name[15];
    assert(pair_device_name(name, sizeof name, 0xa3, 0x10, "1F:2E 8899"));
    assert(strcmp(name, "nova-a310-1f2e") == 0);
    assert(pair_device_name(name, sizeof name, 0, 0xff, "abcdef"));
    assert(strcmp(name, "nova-00ff-abcd") == 0);
    assert(!pair_device_name(name, sizeof name - 1, 0, 0, "1234"));
    assert(!pair_device_name(name, sizeof name, 0, 0, "1:2 3"));
    puts("pair policy: PASS");
    return 0;
}
