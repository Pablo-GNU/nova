#ifndef BOARD_AUDIO_TEST_H
#define BOARD_AUDIO_TEST_H
typedef enum { AUDIO_TEST_IDLE, AUDIO_TEST_LISTENING, AUDIO_TEST_SPEAKING,
               AUDIO_TEST_ERROR } audio_test_state;
int audio_test_start(void);
void audio_test_cancel(void);
audio_test_state audio_test_status(void);
void audio_test_clear_error(void);
#endif
