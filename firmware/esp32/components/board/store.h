#ifndef BOARD_STORE_H
#define BOARD_STORE_H
#include "ui/wifi_portable.h"

/* Unavailable storage is treated as empty and is never erased automatically. */
int store_init(void);
int store_load(wifi_credentials *out);
int store_save(const wifi_credentials *credentials);
int store_load_volume(unsigned *volume);
int store_save_volume(unsigned volume);
int store_load_muted(int *muted);
int store_save_muted(int muted);
int store_load_style(int *gentleman);
int store_save_style(int gentleman);
#endif
