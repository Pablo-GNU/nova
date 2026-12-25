#include "ui/draw.h"
#include <assert.h>
#include <limits.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

int main(void) {
    const int widths[] = {8,12,16};
    for (int f=0; f<3; f++) {
        assert(ui_text_width((ui_font)f, "abc") == widths[f]*3);
        assert(ui_text_width((ui_font)f, "aá…") == widths[f]*3);
        assert(!memcmp(ui_glyph((ui_font)f, 0x10ffff), ui_glyph((ui_font)f, '?'), widths[f] == 8 ? 16 : widths[f] == 12 ? 48 : 64));
    }
    const unsigned char a[] = {0,0,0x7c,0xc6,0xc6,0xc6,0xfe,0xc6,0xc6,0xc6,0xc6,0xc6,0,0,0,0};
    assert(!memcmp(ui_glyph(UI_FONT_16,'A'), a, sizeof a));
    uint16_t *p=calloc(320*480+2,sizeof *p); assert(p); p[0]=0x1234; p[320*480+1]=0x5678;
    ui_canvas c; ui_canvas_init(&c,p+1);
    ui_text(&c,0,0,16,UI_FONT_16,"AA",1); assert(c.dirty_count);
    uint16_t exact[16*320]; memcpy(exact,p+1,sizeof exact);
    memset(p+1,0,320*480*sizeof *p); ui_canvas_init(&c,p+1);
    ui_text(&c,0,0,15,UI_FONT_16,"AA",1);
    assert(memcmp(exact,p+1,sizeof exact));
    uint16_t ellipsis[16*320]; memcpy(ellipsis,p+1,sizeof ellipsis);
    memset(p+1,0,320*480*sizeof *p); ui_canvas_init(&c,p+1);
    ui_text(&c,0,0,8,UI_FONT_16,"…",1); assert(!memcmp(ellipsis,p+1,sizeof ellipsis));
    assert(ui_text_width(UI_FONT_16,"\xe2\x82") == 16);
    memset(p+1,0,320*480*sizeof *p); ui_canvas_init(&c,p+1);
    ui_text(&c,0,0,7,UI_FONT_16,"A",1); assert(c.dirty_count==0);
    char *s=malloc(2); assert(s); s[0]=(char)0xe2; s[1]=0;
    assert(ui_text_width(UI_FONT_16,s)==8); ui_text(&c,10,10,8,UI_FONT_16,s,1); free(s);
    ui_text(&c,-4,-4,8,UI_FONT_16,"A",1); ui_text(&c,319,479,100,UI_FONT_32,"Hello",1);
    ui_text(&c,INT_MIN,INT_MIN,INT_MAX,UI_FONT_16,"A",1); ui_text(&c,INT_MAX,INT_MAX,INT_MAX,UI_FONT_16,"A",1);
    ui_text_centered(&c,INT_MIN,INT_MAX,INT_MAX,INT_MAX,UI_FONT_16,"A",1);
    assert(p[0]==0x1234 && p[320*480+1]==0x5678);
    assert(c.dirty_start%4==0 && c.dirty_count%4==0);
    memset(p+1,0,320*480*sizeof *p); ui_canvas_init(&c,p+1);
    ui_round_rect(&c,0,0,10,10,0,2); assert(p[1]==2 && p[1+9*320+9]==2);
    ui_round_rect(&c,20,20,10,10,3,3); assert(p[1+20*320+20]==0 && p[1+25*320+25]==3);
    ui_round_rect(&c,40,20,10,10,INT_MAX,4); assert(p[1+20*320+40]==0 && p[1+25*320+45]==4);
    ui_round_rect(&c,INT_MIN,INT_MIN,INT_MAX,INT_MAX,INT_MAX,1);
    assert(p[0]==0x1234 && p[320*480+1]==0x5678); free(p);
    puts("text, glyphs, clipping and rounded rectangles: PASS"); return 0;
}
