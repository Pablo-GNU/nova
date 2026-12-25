#include <stdlib.h>

unsigned nova_board_wolfssl_marker(void);

__attribute__((constructor)) static void verify_board_library(void)
{
    if (nova_board_wolfssl_marker() != 0x4e4f5641u) {
        abort();
    }
}
