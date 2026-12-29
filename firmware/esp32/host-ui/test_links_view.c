#include "ui/links_view.h"
#include <assert.h>
#include <stdio.h>

static links_action tap(links_view *v, links_hit hit)
{
    int x, y, w, h;
    assert(links_button_rect(v, hit, &x, &y, &w, &h));
    links_action a = links_touch(v, 1, x + w/2, y + h/2);
    assert(a.kind == LINKS_ACT_NONE);
    return links_touch(v, 0, x + w/2, y + h/2);
}
static int present(links_view *v, links_hit h)
{
    int x, y, w, z;
    return links_button_rect(v, h, &x, &y, &w, &z);
}
static void geometry(links_view *v)
{
    for (int i = LINKS_HIT_BACK; i <= LINKS_HIT_CONTINUE; i++) {
        int x,y,w,h;
        if (!links_button_rect(v, (links_hit)i, &x,&y,&w,&h)) continue;
        assert(x >= 0 && y >= 0 && w > 0 && h >= 44 && x+w <= 320 && y+h <= 480);
        for (int j = i+1; j <= LINKS_HIT_CONTINUE; j++) {
            int a,b,c,d;
            if (links_button_rect(v, (links_hit)j, &a,&b,&c,&d))
                assert(x+w <= a || a+c <= x || y+h <= b || b+d <= y);
        }
    }
}
int main(void)
{
    links_view v = {0};
    links_open(&v);
    assert(v.screen == LINKS_HOME && present(&v, LINKS_HIT_BACK));
    assert(!present(&v, LINKS_HIT_NOVA) && !present(&v, LINKS_HIT_TAILSCALE));
    assert(present(&v, LINKS_HIT_QR) && !present(&v, LINKS_HIT_ALL));
    assert(tap(&v, LINKS_HIT_BACK).kind == LINKS_ACT_CLOSE);
    assert(tap(&v, LINKS_HIT_QR).kind == LINKS_ACT_NONE && v.screen == LINKS_QR);
    assert(!present(&v, LINKS_HIT_CONTINUE)); geometry(&v);
    v.tailscale = SETTINGS_TAILSCALE_CONNECTED; links_update(&v);
    assert(present(&v, LINKS_HIT_CONTINUE));
    assert(tap(&v, LINKS_HIT_CONTINUE).kind == LINKS_ACT_NONE && v.screen == LINKS_HOME);
    v.nova_linked = 1; v.tailscale_identity = 1;
    v.tailscale = SETTINGS_TAILSCALE_LOGIN;
    assert(present(&v, LINKS_HIT_NOVA) && present(&v, LINKS_HIT_TAILSCALE));
    assert(present(&v, LINKS_HIT_QR) && present(&v, LINKS_HIT_ALL)); geometry(&v);
    int x,y,w,h; assert(links_button_rect(&v, LINKS_HIT_NOVA, &x,&y,&w,&h));
    links_touch(&v, 1, x+1,y+1); v.nova_linked = 0; links_update(&v);
    assert(links_touch(&v, 0, x+1,y+1).kind == LINKS_ACT_NONE && v.screen == LINKS_HOME);
    v.nova_linked = 1;
    links_touch(&v, 1, x+1,y+1);
    assert(links_touch(&v, 0, 0,479).kind == LINKS_ACT_NONE && v.screen == LINKS_HOME);
    assert(tap(&v, LINKS_HIT_ALL).kind == LINKS_ACT_NONE && v.screen == LINKS_CONFIRM);
    assert(v.targets == LINKS_TARGET_ALL); geometry(&v);
    assert(links_touch(&v, 0, 240,400).kind == LINKS_ACT_NONE && v.screen == LINKS_CONFIRM);
    links_action a = tap(&v, LINKS_HIT_CONFIRM);
    assert(a.kind == LINKS_ACT_RESET && a.targets == LINKS_TARGET_ALL && v.screen == LINKS_BUSY);
    assert(!present(&v, LINKS_HIT_BACK)); geometry(&v);
    links_result(&v, LINKS_TARGET_NOVA);
    assert(v.screen == LINKS_FAILED && v.done == LINKS_TARGET_NOVA && v.failed == LINKS_TARGET_TAILSCALE);
    geometry(&v); a = tap(&v, LINKS_HIT_RETRY);
    assert(a.kind == LINKS_ACT_RESET && a.targets == LINKS_TARGET_TAILSCALE && v.screen == LINKS_BUSY);
    links_result(&v, LINKS_TARGET_TAILSCALE);
    assert(v.screen == LINKS_DONE && v.done == LINKS_TARGET_ALL && v.failed == 0); geometry(&v);
    assert(tap(&v, LINKS_HIT_CONTINUE).kind == LINKS_ACT_CLOSE);
    links_open(&v); v.nova_linked = 0; v.tailscale_identity = 1;
    tap(&v, LINKS_HIT_ALL); assert(v.targets == LINKS_TARGET_TAILSCALE);
    tap(&v, LINKS_HIT_CANCEL); assert(v.screen == LINKS_HOME);
    tap(&v, LINKS_HIT_TAILSCALE); tap(&v, LINKS_HIT_CONFIRM);
    links_result(&v, 0); assert(v.screen == LINKS_FAILED && v.failed == LINKS_TARGET_TAILSCALE);
    tap(&v, LINKS_HIT_BACK); assert(v.screen == LINKS_HOME);
    tap(&v, LINKS_HIT_TAILSCALE); tap(&v, LINKS_HIT_CONFIRM);
    links_result(&v, LINKS_TARGET_TAILSCALE);
    assert(v.screen == LINKS_DONE); tap(&v, LINKS_HIT_CONTINUE); assert(v.screen == LINKS_QR);
    tap(&v, LINKS_HIT_BACK); assert(v.screen == LINKS_HOME);
    links_result(&v, LINKS_TARGET_ALL); assert(v.screen == LINKS_HOME);
    v.nova_linked = 1; v.tailscale_identity = 0;
    tap(&v, LINKS_HIT_ALL); assert(v.targets == LINKS_TARGET_NOVA);
    puts("links state: PASS");
    return 0;
}
