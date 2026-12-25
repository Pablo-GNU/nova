#include "ui/record.h"
#include <assert.h>
#include <stdio.h>
#include <string.h>
int main(void)
{
    uint8_t data[32000];
    uint8_t blob[32016];
    const uint8_t *decoded = NULL;
    size_t len = 0;
    for (size_t i = 0; i < sizeof data; i++) data[i] = (uint8_t)i;
    size_t n = record_encode(blob, sizeof blob, RECORD_BOUND, data, sizeof data);
    assert(n == sizeof blob);
    assert(record_decode(blob, n, RECORD_BOUND, &decoded, &len));
    assert(len == sizeof data && !memcmp(data, decoded, len));
    assert(!record_decode(blob, n - 1, RECORD_BOUND, &decoded, &len));
    assert(!record_decode(blob, n, RECORD_KEY, &decoded, &len));
    blob[n - 1] ^= 1;
    assert(!record_decode(blob, n, RECORD_BOUND, &decoded, &len));
    blob[n - 1] ^= 1;
    blob[4] ^= 1;
    assert(!record_decode(blob, n, RECORD_BOUND, &decoded, &len));
    blob[4] ^= 1;
    blob[8] ^= 1;
    assert(!record_decode(blob, n, RECORD_BOUND, &decoded, &len));
    assert(!record_encode(blob, 10, RECORD_KEY, data, sizeof data));
    puts("identity records: PASS");
    return 0;
}
