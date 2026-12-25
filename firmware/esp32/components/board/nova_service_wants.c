#include "nova_service_wants.h"

#include <string.h>

int nova_service_wants(const void *data, size_t length)
{
    static const char needle[] = "control.quiet.";
    if (length <= 512) {
        return 1;
    }
    if (!data) {
        return 0;
    }
    const unsigned char *bytes = data;
    for (size_t i = 0; i <= length - (sizeof(needle) - 1); i++) {
        if (memcmp(bytes + i, needle, sizeof(needle) - 1) == 0) {
            return 1;
        }
    }
    return 0;
}
