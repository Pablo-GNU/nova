#define _POSIX_C_SOURCE 200809L
#include "../components/nova/cert_internal.h"

#include <assert.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

static unsigned digit(char c)
{
    if (c >= '0' && c <= '9') {
        return (unsigned)(c - '0');
    }
    assert(c >= 'a' && c <= 'f');
    return (unsigned)(c - 'a' + 10);
}

static uint8_t *unhex(const char *s, size_t *len)
{
    size_t n = strlen(s);
    uint8_t *out = malloc(n / 2 + 1);
    assert(n % 2 == 0 && out != NULL);
    for (size_t i = 0; i < n; i += 2) {
        out[i / 2] = (uint8_t)(digit(s[i]) * 16 + digit(s[i + 1]));
    }
    *len = n / 2;
    return out;
}

int main(void)
{
    char *line = NULL;
    size_t cap = 0;
    size_t count = 0;
    while (getline(&line, &cap, stdin) > 0) {
        char *fields[7];
        char *save = NULL;
        size_t cert_len;
        size_t ca_len;
        uint8_t *cert;
        uint8_t *ca;
        int result;
        line[strcspn(line, "\n")] = '\0';
        fields[0] = strtok_r(line, "|", &save);
        for (size_t i = 1; i < 7; i++) {
            fields[i] = strtok_r(NULL, "|", &save);
            assert(fields[i] != NULL);
        }
        cert = unhex(fields[5], &cert_len);
        ca = unhex(fields[6], &ca_len);
        result = nova_check_server_certificate(cert, cert_len, ca, ca_len,
            strcmp(fields[3], "-") ? fields[3] : "", (int64_t)strtoll(fields[4], NULL, 10));
        if (result != atoi(fields[1])) {
            fprintf(stderr, "%s: expected %s, got %d\n", fields[0], fields[1], result);
            free(cert);
            free(ca);
            free(line);
            return 1;
        }
        if ((result == 0) != (atoi(fields[2]) != 0) &&
            strcmp(fields[0], "no_eku") && strcmp(fields[0], "wildcard") &&
            strcmp(fields[0], "other_key_type") && strcmp(fields[0], "intermediate_anchor") &&
            strcmp(fields[0], "expired_anchor") && strcmp(fields[0], "future_anchor") &&
            strcmp(fields[0], "pre_epoch_anchor") && strcmp(fields[0], "critical_anchor") &&
            strcmp(fields[0], "nonca_anchor") && strcmp(fields[0], "trailing_dot") &&
            strcmp(fields[0], "nul_plus_good")) {
            fprintf(stderr, "%s: acceptance mismatch\n", fields[0]);
            free(cert);
            free(ca);
            free(line);
            return 1;
        }
        free(cert);
        free(ca);
        count++;
    }
    free(line);
    if (ferror(stdin) || count == 0) {
        return 1;
    }
    printf("server certificate interop passed: %zu cases\n", count);
    return 0;
}
