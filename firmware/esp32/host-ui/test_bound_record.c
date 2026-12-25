#include "ui/bound_record.h"
#include <assert.h>
#include <stdio.h>
#include <string.h>
static uint8_t encoded[65536];
static uint8_t altered[65536];
int main(void)
{
    bound_record source = {0}, decoded;
    source.node = (bound_slice){(const uint8_t *)"node-1", 6};
    source.addresses[0] = (bound_slice){(const uint8_t *)"192.168.50.20:7444", 18};
    source.count = 1;
    source.ca = (bound_slice){(const uint8_t *)"ca-data", 7};
    source.certificate = (bound_slice){(const uint8_t *)"cert-data", 9};
    size_t len = bound_record_encode(encoded, sizeof encoded, &source);
    assert(len && bound_record_decode(&decoded, encoded, len));
    assert(decoded.count == 1 && decoded.node.length == 6);
    assert(!memcmp(decoded.node.data, source.node.data, 6));
    assert(decoded.addresses[0].length == source.addresses[0].length);
    assert(!memcmp(decoded.addresses[0].data, source.addresses[0].data,
                   source.addresses[0].length));
    assert(decoded.ca.length == source.ca.length);
    assert(!memcmp(decoded.ca.data, source.ca.data, source.ca.length));
    assert(decoded.certificate.length == source.certificate.length);
    assert(!memcmp(decoded.certificate.data, source.certificate.data, source.certificate.length));
    for (size_t i = 0; i < len; i++) assert(!bound_record_decode(&decoded, encoded, i));
    memcpy(altered, encoded, len);
    altered[len] = 0;
    assert(!bound_record_decode(&decoded, altered, len + 1));
    memcpy(altered, encoded, len);
    altered[0] = 0;
    assert(!bound_record_decode(&decoded, altered, len));
    altered[0] = 17;
    assert(!bound_record_decode(&decoded, altered, len));
    memcpy(altered, encoded, len);
    altered[1] = 0xff;
    altered[2] = 0xff;
    altered[3] = 0xff;
    altered[4] = 0xff;
    assert(!bound_record_decode(&decoded, altered, len));
    memcpy(altered, encoded, len);
    altered[5] = 0;
    assert(!bound_record_decode(&decoded, altered, len));
    source.count = 17;
    assert(!bound_record_encode(altered, sizeof altered, &source));
    source.count = 1;
    source.addresses[0].length = 256;
    assert(!bound_record_encode(altered, sizeof altered, &source));
    source.addresses[0].length = 18;
    source.node = (bound_slice){(const uint8_t *)"n\0x", 3};
    assert(!bound_record_encode(altered, sizeof altered, &source));
    uint32_t random = 0x12345678;
    for (int i = 0; i < 20000; i++) {
        memcpy(altered, encoded, len);
        random = random * 1664525u + 1013904223u;
        altered[random % len] ^= (uint8_t)(1u << (random % 8));
        (void)bound_record_decode(&decoded, altered, len);
    }
    uint8_t long_text[256];
    memset(long_text, 'a', sizeof long_text);
    source.node = (bound_slice){long_text, 255};
    source.count = BOUND_MAX_ADDRS;
    for (size_t i = 0; i < source.count; i++) {
        source.addresses[i] = (bound_slice){long_text, 255};
    }
    len = bound_record_encode(encoded, sizeof encoded, &source);
    assert(len && bound_record_decode(&decoded, encoded, len));
    assert(decoded.count == BOUND_MAX_ADDRS && decoded.node.length == 255);
    for (size_t i = 0; i < decoded.count; i++) {
        assert(decoded.addresses[i].length == 255);
        assert(!memcmp(decoded.addresses[i].data, long_text, 255));
    }
    source.node.length = 256;
    assert(!bound_record_encode(altered, sizeof altered, &source));
    source.node.length = 255;
    source.count = 0;
    assert(!bound_record_encode(altered, sizeof altered, &source));
    puts("bound record: PASS");
    return 0;
}
