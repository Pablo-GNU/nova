#ifndef BOARD_UNLINK_H
#define BOARD_UNLINK_H
/* Caller must stop pairing and restart immediately after unlinking; no lock is held. */
int unlink_nova(void);
int unlink_nova_gone(int unlinked);
/* Only call when the device key is absent. */
int unlink_leftovers(void);
#endif
