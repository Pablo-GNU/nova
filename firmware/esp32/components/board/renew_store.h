#ifndef BOARD_RENEW_STORE_H
#define BOARD_RENEW_STORE_H

#include "nova/renewer.h"

typedef struct renew_store renew_store;

renew_store *renew_store_new(void);
void renew_store_free(renew_store *store);
int renew_store_load(void *ctx, int slot, const nova_bundle **record);
int renew_store_save(void *ctx, int slot, const nova_bundle *record);
int renew_store_erase(void *ctx, int slot);

#endif
