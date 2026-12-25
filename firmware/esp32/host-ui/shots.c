#include "ui/draw.h"
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
static uint16_t pixels[320*480];
static const char glyphs[] = " !\"#$%&'()*+,-./0123456789:;<=>?@ABCDEFGHIJKLMNOPQRSTUVWXYZ[\\]^_`abcdefghijklmnopqrstuvwxyz{|}~áéíóúüñÁÉÍÓÚÜÑ¿¡«»…•";
int main(int argc, char **argv) {
    ui_canvas c; ui_canvas_init(&c,pixels); ui_rect(&c,0,0,320,480,0x1082);
    if (argc > 1 && !strcmp(argv[1],"glyphs")) {
        const unsigned char *p=(const unsigned char *)glyphs;
        char cells[120][5]={{0}}; int n=0;
        while (*p && n<120) {
            int k=0; cells[n][k++]=(char)*p++;
            while ((*p & 0xc0)==0x80 && k<4) cells[n][k++]=(char)*p++;
            n++;
        }
        int y=4;
        for (int f=0;f<3;f++) {
            int w=ui_font_width((ui_font)f), h=ui_font_height((ui_font)f);
            for (int i=0;i<n;i++) ui_text(&c,(i%20)*w,y+(i/20)*h,w,(ui_font)f,cells[i],0xffff);
            y += 6*h+8;
        }
    } else {
        ui_text(&c,16,30,288,UI_FONT_24,"Elige tu red Wi-Fi",0xffff);
        ui_text(&c,16,85,288,UI_FONT_16,"Contraseña incorrecta.",0xffff);
        ui_text(&c,16,110,288,UI_FONT_16,"Inténtalo de nuevo.",0xffff);
        ui_text(&c,16,160,288,UI_FONT_24,"¿Olvidar esta red?",0xffff);
        ui_round_rect(&c,30,230,260,70,20,0x35de);
        ui_text_centered(&c,30,230,260,70,UI_FONT_24,"Conectar",0xffff);
    }
    for (size_t i=0;i<320*480;i++) {
        unsigned v=pixels[i]; unsigned char rgb[3]={(unsigned char)(((v>>11)&31)*255/31),(unsigned char)(((v>>5)&63)*255/63),(unsigned char)((v&31)*255/31)};
        if (fwrite(rgb,1,3,stdout)!=3) return 1;
    }
    return 0;
}
