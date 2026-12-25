#ifndef BOARD_CRYPTO_LOCK_H
#define BOARD_CRYPTO_LOCK_H

int crypto_lock_init(void);
void crypto_lock(void);
void crypto_unlock(void);
void crypto_session_set(int active);
int crypto_session_active(void);

#endif
