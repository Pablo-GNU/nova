#ifndef BOARD_AUDIO_DMA_H
#define BOARD_AUDIO_DMA_H

#define AUDIO_RATE 16000u
#define AUDIO_DMA_DESCRIPTORS 4u
#define AUDIO_BLOCK 80u
/* One descriptor may already be full: (4 - 1) * 80 / 16000 = 15 ms. */
#define AUDIO_DMA_SAFE_US ((AUDIO_DMA_DESCRIPTORS - 1u) * AUDIO_BLOCK * 1000000u / AUDIO_RATE)

#endif
