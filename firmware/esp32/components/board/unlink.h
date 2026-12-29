#ifndef BOARD_UNLINK_H
#define BOARD_UNLINK_H
/* Caller must stop pairing and restart immediately after unlinking; no lock is held. */
int unlink_nova(void);
/* Only call when the device key is absent. */
int unlink_leftovers(void);
#endif
