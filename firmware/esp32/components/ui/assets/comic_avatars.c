#include "ui/comic_assets.h"

#ifndef COMIC_AVATAR_BIN

#error "COMIC_AVATAR_BIN must name the avatar binary"

#endif

extern const unsigned char comic_avatar_data[];

__asm__(".pushsection .rodata\n"

        ".balign 4\n"

        ".global comic_avatar_data\n"

        "comic_avatar_data:\n"

        ".incbin \"" COMIC_AVATAR_BIN "\"\n"

        ".popsection\n");

const comic_image comic_hood_rest = {
    175, 210, 17, 0,
    (const uint16_t *)(comic_avatar_data + 0),
    comic_avatar_data + 73500
};

const comic_image comic_hood_listen = {
    201, 239, 4, -2,
    (const uint16_t *)(comic_avatar_data + 110250),
    comic_avatar_data + 206328
};

const comic_image comic_hood_think0 = {
    184, 222, 19, -1,
    (const uint16_t *)(comic_avatar_data + 254368),
    comic_avatar_data + 336064
};

const comic_image comic_hood_think1 = {
    185, 226, 21, -1,
    (const uint16_t *)(comic_avatar_data + 376912),
    comic_avatar_data + 460532
};

const comic_image comic_hood_think2 = {
    188, 228, 21, 0,
    (const uint16_t *)(comic_avatar_data + 502342),
    comic_avatar_data + 588070
};

const comic_image comic_hood_talk1 = {
    55, 35, 77, 99,
    (const uint16_t *)(comic_avatar_data + 630934),
    comic_avatar_data + 634784
};

const comic_image comic_hood_talk2 = {
    55, 37, 77, 99,
    (const uint16_t *)(comic_avatar_data + 636710),
    comic_avatar_data + 640780
};

const comic_image comic_gentle_rest = {
    209, 135, 1, 38,
    (const uint16_t *)(comic_avatar_data + 642816),
    comic_avatar_data + 699246
};

const comic_image comic_gentle_listen = {
    239, 156, -14, 40,
    (const uint16_t *)(comic_avatar_data + 727462),
    comic_avatar_data + 802030
};

const comic_image comic_gentle_think0 = {
    209, 149, 1, 31,
    (const uint16_t *)(comic_avatar_data + 839314),
    comic_avatar_data + 901596
};

const comic_image comic_gentle_think1 = {
    210, 155, 0, 28,
    (const uint16_t *)(comic_avatar_data + 932738),
    comic_avatar_data + 997838
};

const comic_image comic_gentle_think2 = {
    207, 159, 2, 26,
    (const uint16_t *)(comic_avatar_data + 1030388),
    comic_avatar_data + 1096214
};

const comic_image comic_gentle_talk1 = {
    210, 85, 1, 92,
    (const uint16_t *)(comic_avatar_data + 1129128),
    comic_avatar_data + 1164828
};

const comic_image comic_gentle_talk2 = {
    211, 88, 1, 92,
    (const uint16_t *)(comic_avatar_data + 1182678),
    comic_avatar_data + 1219814
};
