#ifndef UI_VOICE_PLAY_H
#define UI_VOICE_PLAY_H

#include <stddef.h>
#include <stdint.h>

typedef enum {
    VOICE_PLAY_PENDING,
    VOICE_PLAY_FINISHED,
    VOICE_PLAY_CANCELLED,
    VOICE_PLAY_FAILED
} voice_play_result;

typedef struct {
    int (*begin)(void *ctx);
    size_t (*write)(void *ctx, const int16_t *samples, size_t count);
    void (*end)(void *ctx);
    voice_play_result (*done)(void *ctx);
    int (*cancel)(void *ctx);
    void (*finished)(void *ctx, uint32_t stream, int ok);
    void *ctx;
} voice_play_driver;

typedef struct {
    uint32_t id;
    size_t count;
    int ended;
    int failed;
} voice_play_stream;

typedef struct {
    voice_play_driver driver;
    int16_t *storage;
    size_t capacity;
    size_t read;
    size_t used;
    voice_play_stream streams[4];
    size_t count;
    uint32_t rejected;
    int has_rejected;
    int open;
    int active;
    int ending;
    int cancelling;
    int retry_cancel;
} voice_play;

int voice_play_init(voice_play *queue, int16_t *storage, size_t capacity,
                    const voice_play_driver *driver);
void voice_play_start(voice_play *queue, uint32_t stream);
void voice_play_write(voice_play *queue, const int16_t *samples, size_t count);
void voice_play_end(voice_play *queue);
void voice_play_stop(voice_play *queue);
void voice_play_pump(voice_play *queue);

#endif
