#include <assert.h>
#include <string.h>
#include "ui/comic_status.h"

int main(void)
{
    comic_status_input in = {0};
    in.link = NOVA_LINK_NETWORK_DOWN;
    in.voice = NOVA_VOICE_IDLE;
    in.muted = 1;
    comic_status result = comic_status_map(&in);
    assert(result.screen == COMIC_OFFLINE && !result.accepts_press && !result.body);
    in.link = NOVA_LINK_CONNECTED;
    result = comic_status_map(&in);
    assert(result.screen == COMIC_MUTED && !result.accepts_press);
    in.muted = 0;
    result = comic_status_map(&in);
    assert(result.screen == COMIC_IDLE && result.accepts_press && !result.body);
    in.hour = 23;
    in.idle_ms = 60000;
    assert(comic_status_map(&in).screen == COMIC_IDLE);
    in.clock_valid = 1;
    in.hour = 23;
    in.idle_ms = 60000;
    assert(comic_status_map(&in).screen == COMIC_NIGHT);
    in.hour = 6;
    assert(comic_status_map(&in).screen == COMIC_NIGHT);
    in.hour = 7;
    assert(comic_status_map(&in).screen == COMIC_IDLE);
    in.hour = 23;
    in.idle_ms = 59999;
    assert(comic_status_map(&in).screen == COMIC_IDLE);
    in.notice_text = "No te he oído";
    result = comic_status_map(&in);
    assert(result.screen == COMIC_IDLE && result.accepts_press &&
           strcmp(result.body, in.notice_text) == 0);
    in.error_text = "Error";
    result = comic_status_map(&in);
    assert(result.screen == COMIC_ERROR && result.accepts_press &&
           strcmp(result.body, in.error_text) == 0);
    in.error_text = NULL;
    in.notice_text = NULL;
    in.muted = 1;
    in.voice = NOVA_VOICE_LISTENING;
    result = comic_status_map(&in);
    assert(result.screen == COMIC_LISTENING && result.accepts_press);
    in.follow_up = 1;
    result = comic_status_map(&in);
    assert(result.screen == COMIC_FOLLOW_UP && result.accepts_press);
    in.voice = NOVA_VOICE_THINKING;
    result = comic_status_map(&in);
    assert(result.screen == COMIC_THINKING && result.accepts_press);
    in.voice = NOVA_VOICE_SPEAKING;
    result = comic_status_map(&in);
    assert(result.screen == COMIC_SPEAKING && result.accepts_press);
    in.voice = NOVA_VOICE_OFFLINE;
    assert(comic_status_map(&in).screen == COMIC_OFFLINE);
    assert(comic_status_map(NULL).screen == COMIC_OFFLINE);
    return 0;
}
