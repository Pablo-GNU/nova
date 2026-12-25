#define _POSIX_C_SOURCE 200809L
#include "nova/bundle.h"

#include <stdio.h>
#include <stdlib.h>
#include <string.h>

#define LINE_CAP (1024u * 1024u)

static int digit(char c)
{
    if (c >= '0' && c <= '9') {
        return c - '0';
    }
    if (c >= 'a' && c <= 'f') {
        return c - 'a' + 10;
    }
    return -1;
}

static unsigned char *unhex(const char *s, size_t *len)
{
    size_t n = strlen(s);
    unsigned char *p;
    if (n % 2 != 0) {
        return NULL;
    }
    p = malloc(n / 2 + 1);
    if (p == NULL) {
        return NULL;
    }
    for (size_t i = 0; i < n; i += 2) {
        int a = digit(s[i]);
        int b = digit(s[i + 1]);
        if (a < 0 || b < 0) {
            free(p);
            return NULL;
        }
        p[i / 2] = (unsigned char)(a * 16 + b);
    }
    *len = n / 2;
    return p;
}

int main(void)
{
    char *line = malloc(LINE_CAP);
    size_t count = 0;
    int status = 1;
    if (line == NULL) {
        return 1;
    }
    while (fgets(line, LINE_CAP, stdin) != NULL) {
        char *fields[7];
        char *save = NULL;
        size_t bundle_len;
        size_t sig_len;
        unsigned char *bundle;
        unsigned char *sig;
        nova_bundle out = {0};
        int ret;
        size_t n = strlen(line);
        if (n == 0 || line[n - 1] != '\n') {
            goto done;
        }
        line[n - 1] = '\0';
        fields[0] = strtok_r(line, "|", &save);
        for (size_t i = 1; i < 7; i++) {
            fields[i] = strtok_r(NULL, "|", &save);
        }
        if (fields[6] == NULL || strtok_r(NULL, "|", &save) != NULL) {
            goto done;
        }
        bundle = unhex(fields[5], &bundle_len);
        sig = unhex(fields[6], &sig_len);
        if (bundle == NULL || sig == NULL) {
            free(bundle);
            free(sig);
            goto done;
        }
        ret = nova_bundle_verify(bundle, bundle_len, sig, sig_len,
            strcmp(fields[2], "-") == 0 ? NULL : fields[2], fields[3],
            (int64_t)strtoll(fields[4], NULL, 10), &out);
        free(bundle);
        free(sig);
        if (ret != atoi(fields[1])) {
            fprintf(stderr, "%s: expected %s, got %d\n", fields[0], fields[1], ret);
            nova_bundle_free(&out);
            goto done;
        }
        if (ret == 0) {
            if (out.node_id == NULL || strcmp(out.node_id, "esp-test") != 0 ||
                out.core_addrs_count != 1 || out.core_addrs == NULL ||
                strcmp(out.core_addrs[0], "localhost:1234") != 0 ||
                out.ca_cert == NULL || out.ca_cert_len == 0 ||
                out.client_cert == NULL || out.client_cert_len == 0) {
                nova_bundle_free(&out);
                goto done;
            }
        } else if (out.node_id || out.core_addrs || out.core_addrs_count || out.ca_cert ||
            out.ca_cert_len || out.client_cert || out.client_cert_len) {
            nova_bundle_free(&out);
            goto done;
        }
        nova_bundle_free(&out);
        count++;
    }
    if (ferror(stdin) || count == 0) {
        goto done;
    }
    printf("bundle interop passed: %zu cases\n", count);
    status = 0;
done:
    free(line);
    return status;
}
