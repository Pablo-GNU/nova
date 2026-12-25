#ifndef NOVA_HOST_BOARD_OVERRIDE_H
#define NOVA_HOST_BOARD_OVERRIDE_H

/* The real board user_settings.h is included by wolfSSL's settings.h. */
#ifndef WOLFSSL_USER_SETTINGS
#error "board configuration requires WOLFSSL_USER_SETTINGS"
#endif
/* Linux has no FreeRTOS headers or ESP SDK allocator; retain their crypto defaults. */
#define INC_FREERTOS_H
#define INC_TASK_H
#define __ESP_SDK_LIB_H__
#include <wolfssl/wolfcrypt/settings.h>

/* The PC uses its OS clock, entropy, socket/allocator APIs and software crypto. */
#undef WOLFSSL_ESPIDF
#undef WOLFSSL_ESP32
#undef WOLFSSL_ESP32_CRYPT
#undef FREERTOS
#undef WOLFSSL_LWIP
#undef XMALLOC
#undef XREALLOC
#undef XFREE
/* Linux getrandom replaces the unavailable ESP hardware entropy source. */
#define WOLFSSL_GETRANDOM

#if !defined(SINGLE_THREADED) || !defined(NO_FILESYSTEM) || !defined(NO_PSK) || \
    !defined(WOLFSSL_TLS13) || !defined(WOLFSSL_WC_ML_KEM_1024) || \
    !defined(WOLFSSL_HAVE_MLDSA) || !defined(WOLFSSL_NO_ML_DSA_44) || \
    !defined(WOLFSSL_NO_ML_DSA_65) || !defined(WOLFSSL_MLDSA_SIGN_SMALL_MEM) || \
    !defined(WOLFSSL_MLDSA_VERIFY_SMALL_MEM) || !defined(WOLFSSL_MLDSA_MAKE_KEY_SMALL_MEM) || \
    !defined(WOLFSSL_MLKEM_MAKEKEY_SMALL_MEM) || !defined(WOLFSSL_MLKEM_ENCAPSULATE_SMALL_MEM)
#error "board wolfSSL settings are missing"
#endif
/* A later include of the generated host options.h must be a build failure. */
#pragma GCC poison WOLFSSL_OPTIONS_H
#endif
