#define _POSIX_C_SOURCE 200809L
#include "nova/zone.h"
#include <assert.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <time.h>

#define ENVELOPE "{\"v\":1,\"id\":\"i\",\"node\":\"n\",\"type\":\"control.quiet.changed\",\"payload\":{\"snapshot\":{\"version\":1,\"tz\":\"Europe/Madrid\",\"schedules\":[{\"id\":\"a\",\"name\":\"week\",\"days\":[1,3,5],\"start\":\"00:00\",\"end\":\"07:30\",\"devices\":[\"all\"],\"enabled\":true}],\"manual\":[],\"skips\":[],\"state\":{\"active\":true,\"source\":\"schedule\",\"schedule_name\":\"week\",\"until_ms\":100},\"revision\":1"

int main(void)
{
    const char *valid[] = {"CST6", "CET-1CEST,M3.5.0,M10.5.0/3", "EST5EDT,M3.2.0,M11.1.0", "<+0530>-5:30", "<-03>3", "<+01>-1", "IST-1GMT0,M10.5.0,M3.5.0/1", "EET-2EEST,M3.4.4/50,M10.4.4/50", "<-02>2<-01>,M3.5.0/-1,M10.5.0/0", "AAA0BBB,J1/167:59:59,365", "ABCDEFGHIJKLMNOPQRSTUVWXYZABCDEFGHIJKLMNOPQRSTU0"};
    const char *invalid[] = {"", "CST", "6", "CST6;x", "ABCDEFGHIJKLMNOPQRSTUVWXYZABCDEFGHIJKLMNOPQRSTUVW0", "CST6\n", "<>3", "CST6DST,", "CST25", "CST1234", "CST6:60", "CST6DST,M13.1.0,M1.1.0", "CST6DST,J0,365", "CST6DST,0/168,365", "CST6DST,M1.1.7,M1.1.0"};
    for (size_t i = 0; i < sizeof(valid)/sizeof(valid[0]); ++i) assert(nova_zone_valid(valid[i]));
    for (size_t i = 0; i < sizeof(invalid)/sizeof(invalid[0]); ++i) assert(!nova_zone_valid(invalid[i]));
    assert(!nova_zone_valid(NULL));
    const char *messages[] = {ENVELOPE ",\"tz_posix\":\"CST6\"}}}", ENVELOPE "}}}", ENVELOPE ",\"tz_posix\":\"CST6;bad\"}}}", ENVELOPE ",\"tz_posix\":42}}}", ENVELOPE ",\"tz_posix\":\"CST6\\u0000x\"}}}", ENVELOPE ",\"tz_posix\":\"CST6\",\"tz_posix\":\"CST6\"}}}", "{}", ENVELOPE "}}"};
    int expected[] = {1, 0, -1, -1, -1, -1, -1, -1};
    char out[NOVA_ZONE_RULE_MAX + 1];
    for (size_t i = 0; i < sizeof(messages)/sizeof(messages[0]); ++i) {
        memset(out, 'X', sizeof(out));
        assert(nova_zone_from_message(out, messages[i], strlen(messages[i])) == expected[i]);
        if (expected[i] == 1) assert(!strcmp(out, "CST6"));
        else for (size_t j = 0; j < sizeof(out); ++j) assert(out[j] == 'X');
    }
    nova_zone_action action = nova_zone_decide("CST6", "EST5", 1);
    assert(action.apply && action.save);
    action = nova_zone_decide("CST6", "CST6", 1);
    assert(!action.apply && !action.save);
    action = nova_zone_decide("CST6", "CST6", 0);
    assert(!action.apply && action.save);
    action = nova_zone_decide("CST6", "invalid", 0);
    assert(!action.apply && !action.save);
    const char *rules[][2] = {
        {"<-02>2<-01>,M3.5.0/-1,M10.5.0/0", "<-02>2<-01>,M3.5.0/0,M10.5.0/0"},
        {"AAA0BBB,M3.1.0/-1:30,M10.1.0/-2:15:30", "AAA0BBB,M3.1.0/0,M10.1.0/0"},
        {"EET-2EEST,M3.4.4/50,M10.4.4/50", "EET-2EEST,M3.4.4/50,M10.4.4/50"},
        {"EET-2EEST,M4.5.5/0,M10.5.4/24", "EET-2EEST,M4.5.5/0,M10.5.4/24"}
    };
    for (size_t i = 0; i < sizeof(rules)/sizeof(rules[0]); ++i) {
        char message[512];
        assert(nova_zone_valid(rules[i][0]));
        snprintf(message, sizeof(message), ENVELOPE ",\"tz_posix\":\"%s\"}}}", rules[i][0]);
        assert(nova_zone_from_message(out, message, strlen(message)) == 1);
        assert(!strcmp(out, rules[i][1]));
        assert(nova_zone_valid(out) && strlen(out) <= NOVA_ZONE_RULE_MAX);
    }
    char mutated[sizeof(ENVELOPE) + 32];
    const char *original = messages[0];
    unsigned seed = 1;
    for (int i = 0; i < 5000; ++i) {
        size_t n = strlen(original);
        memcpy(mutated, original, n + 1);
        seed = seed * 1664525u + 1013904223u;
        size_t pos = seed % n;
        seed = seed * 1664525u + 1013904223u;
        mutated[pos] = (char)(seed >> 24);
        (void)nova_zone_from_message(out, mutated, n);
    }
    struct tm tm;
    time_t winter = 1798810200; /* 2027-01-01 13:30 UTC */
    assert(setenv("TZ", "CST6", 1) == 0); tzset();
    assert(localtime_r(&winter, &tm) && tm.tm_hour == 7 && tm.tm_min == 30);
    assert(setenv("TZ", "EST5EDT,M3.2.0,M11.1.0", 1) == 0); tzset();
    time_t before = 1805007540, after = 1805007660; /* 2027-03-14 06:59 / 07:01 UTC */
    assert(localtime_r(&before, &tm) && tm.tm_hour == 1 && tm.tm_min == 59);
    assert(localtime_r(&after, &tm) && tm.tm_hour == 3 && tm.tm_min == 1);
    puts("zone tests passed");
    return 0;
}
