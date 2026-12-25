#ifndef NOVA_WAKE_FEATURES_H
#define NOVA_WAKE_FEATURES_H

#include <stddef.h>
#include <stdint.h>
#include "tensorflow/lite/experimental/microfrontend/lib/frontend.h"

#ifdef __cplusplus
extern "C" {
#endif

typedef struct {
    struct FrontendState frontend;
} nova_wake_features;

/* The callback must copy the 40 values before returning. */
typedef void (*nova_wake_features_callback)(void *context, const int8_t values[40]);

/* Initialize once before use; a zero return indicates initialization failure. */
int nova_wake_features_init(nova_wake_features *state);
void nova_wake_features_reset(nova_wake_features *state);
void nova_wake_features_free(nova_wake_features *state);
/* Process any number of 16 kHz mono samples; the first frame requires 480 samples. */
void nova_wake_features_process(nova_wake_features *state, const int16_t *samples,
                                size_t count, nova_wake_features_callback callback, void *context);
int8_t nova_wake_features_quantize(uint16_t raw);

#ifdef __cplusplus
}
#endif
#endif
