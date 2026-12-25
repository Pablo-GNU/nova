#ifndef NOVA_WAKE_MODEL_H
#define NOVA_WAKE_MODEL_H

#include <stddef.h>
#include <stdint.h>

#ifdef __cplusplus
extern "C" {
#endif

typedef struct nova_wake_model nova_wake_model;
nova_wake_model *nova_wake_model_create(void);
int nova_wake_model_reset(nova_wake_model *model);
int nova_wake_model_invoke(nova_wake_model *model, const int8_t input[120], uint8_t *output);
size_t nova_wake_model_arena_used(const nova_wake_model *model);
void nova_wake_model_destroy(nova_wake_model *model);

#ifdef __cplusplus
}
#endif
#endif
