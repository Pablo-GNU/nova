#include "nova/quiet.h"
#include <assert.h>
#include <stdio.h>
#include <string.h>

#define PREFIX "{\"version\":1,\"tz\":\"Europe/Madrid\",\"schedules\":["
#define WEEK "{\"id\":\"a\",\"name\":\"week\",\"days\":[1,3,5],\"start\":\"00:00\",\"end\":\"07:30\"," \
    "\"devices\":[\"all\"],\"enabled\":true}"
#define WEEKEND "{\"id\":\"b\",\"name\":\"weekend\",\"days\":[6,7],\"start\":\"00:30\",\"end\":\"05:00\"," \
    "\"devices\":[{\"kind\":\"terminal\"}],\"enabled\":true}"
#define CROSS "{\"id\":\"c\",\"name\":\"cross\",\"days\":[5],\"start\":\"23:00\",\"end\":\"07:00\"," \
    "\"devices\":[{\"device\":\"board\"}],\"enabled\":true}"
#define STATE ",\"state\":{\"active\":true,\"source\":\"schedule\",\"schedule_name\":\"week\"," \
    "\"until_ms\":100},\"revision\":1}"

static void parse(nova_quiet_config *config, const char *json)
{
    assert(nova_quiet_parse(config, json, strlen(json), "board") == 0);
}

static void test_message(void)
{
    static const char snapshot[] = PREFIX WEEK "],\"manual\":[],\"skips\":[]" STATE;
    static const char envelope[] = "{\"v\":1,\"id\":\"i\",\"node\":\"n\","
        "\"type\":\"control.quiet.changed\",\"payload\":{\"snapshot\":"
        PREFIX WEEK "],\"manual\":[],\"skips\":[]" STATE "}}";
    nova_quiet_config expected, actual, before;
    parse(&expected, snapshot);
    assert(nova_quiet_from_message(&actual, envelope, strlen(envelope), "board") == 0);
    assert(!memcmp(&actual, &expected, sizeof(actual)));
    before = actual;
    assert(nova_quiet_from_message(&actual, "{}", 2, "board") == -1);
    assert(!memcmp(&actual, &before, sizeof(actual)));
    assert(nova_quiet_from_message(&actual, envelope, strlen(envelope) - 1, "board") == -1);
    assert(!memcmp(&actual, &before, sizeof(actual)));
}

static void test_windows(void)
{
    static const char json[] = PREFIX WEEK "," WEEKEND "],\"manual\":[],\"skips\":[]" STATE;
    /* Derived by intersecting each day's mask with [start,end); neighbours bracket each edge. */
    static const struct { int day, minute, expected; } cases[] = {
        {1,0,1},{1,1,1},{1,449,1},{1,450,0},{1,451,0},{1,1439,0},
        {2,0,0},{2,449,0},{2,450,0},{2,1439,0},
        {3,0,1},{3,1,1},{3,449,1},{3,450,0},{3,1439,0},
        {4,0,0},{4,449,0},{4,450,0},{4,1439,0},
        {5,0,1},{5,1,1},{5,449,1},{5,450,0},{5,1439,0},
        {6,0,0},{6,29,0},{6,30,1},{6,31,1},{6,299,1},{6,300,0},{6,301,0},{6,1439,0},
        {7,0,0},{7,29,0},{7,30,1},{7,31,1},{7,299,1},{7,300,0},{7,301,0},{7,1439,0}
    };
    nova_quiet_config c;
    parse(&c, json);
    for (size_t i = 0; i < sizeof(cases) / sizeof(cases[0]); ++i) {
        assert(nova_quiet_active(&c, cases[i].day, cases[i].minute, 0) == cases[i].expected);
    }
    assert(nova_quiet_now(&c, 1, 2, 0, 0) == 1);
    assert(nova_quiet_now(&c, 0, 2, 0, 0) == 0);
    assert(c.state_until_ms == 100);
}

static void test_rules(void)
{
    nova_quiet_config c;
    static const char cross[] = PREFIX CROSS "],\"manual\":[],\"skips\":[]" STATE;
    static const char other[] = PREFIX
        "{\"id\":\"a\",\"name\":\"x\",\"days\":[1],\"start\":\"00:00\",\"end\":\"07:30\","
        "\"devices\":[{\"kind\":\"phone\"},{\"device\":\"pc\"}],\"enabled\":true}],"
        "\"manual\":[{\"target\":{\"device\":\"pc\"},\"on\":true}],\"skips\":[]" STATE;
    static const char manual[] = PREFIX WEEK "],\"manual\":[{\"target\":\"all\",\"on\":true},"
        "{\"target\":{\"device\":\"board\"},\"on\":false}],\"skips\":[]" STATE;
    static const char on[] = PREFIX WEEK "],\"manual\":[{\"target\":\"all\",\"on\":true}],"
        "\"skips\":[]" STATE;
    static const char skip[] = PREFIX WEEK "],\"manual\":[],\"skips\":[{\"schedule_id\":\"a\","
        "\"target\":{\"device\":\"board\"},\"until_ms\":100}]" STATE;
    parse(&c, cross);
    assert(!nova_quiet_active(&c, 5, 1379, 0));
    assert(nova_quiet_active(&c, 5, 1380, 0));
    assert(nova_quiet_active(&c, 5, 1439, 0));
    assert(nova_quiet_active(&c, 6, 0, 0));
    assert(nova_quiet_active(&c, 6, 419, 0));
    assert(!nova_quiet_active(&c, 6, 420, 0));
    assert(!nova_quiet_active(&c, 7, 0, 0));
    parse(&c, other);
    assert(!nova_quiet_active(&c, 1, 1, 0));
    parse(&c, manual);
    assert(!nova_quiet_active(&c, 2, 0, 0));
    assert(nova_quiet_active(&c, 1, 0, 0));
    parse(&c, on);
    assert(nova_quiet_active(&c, 2, 0, 0));
    parse(&c, skip);
    assert(!nova_quiet_active(&c, 1, 1, 99));
    assert(nova_quiet_active(&c, 1, 1, 100));
}

static void test_invalid_and_binary(void)
{
    nova_quiet_config c, before, decoded;
    uint8_t bytes[NOVA_QUIET_ENCODED_MAX];
    static const char json[] = PREFIX WEEK "],\"manual\":[],\"skips\":[]" STATE;
    parse(&c, json);
    before = c;
    assert(nova_quiet_parse(&c, "{}", 2, "board") == -1);
    assert(!memcmp(&c, &before, sizeof(c)));
    static char huge[262145];
    memset(huge, ' ', sizeof(huge));
    assert(nova_quiet_parse(&c, huge, sizeof(huge), "board") == -1);
    assert(!memcmp(&c, &before, sizeof(c)));
    int n = nova_quiet_encode(&c, bytes, sizeof(bytes));
    assert(n > 0 && n <= NOVA_QUIET_ENCODED_MAX);
    assert(nova_quiet_decode(&decoded, bytes, (size_t)n) == 0);
    assert(!memcmp(&c, &decoded, sizeof(c)));
    bytes[5] ^= 1;
    before = decoded;
    assert(nova_quiet_decode(&decoded, bytes, (size_t)n) == -1);
    assert(!memcmp(&decoded, &before, sizeof(decoded)));
}

static void test_limits(void)
{
    static char json[30000];
    nova_quiet_config c;
    nova_quiet_config before;
    const char *entries[] = {
        "{\"target\":\"all\",\"on\":true}",
        "{\"schedule_id\":\"a\",\"target\":\"all\",\"until_ms\":100}"
    };
    for (int kind = 0; kind < 2; ++kind) {
        int limit = kind ? 100 : 50;
        for (int count = limit; count <= limit + 1; ++count) {
            size_t pos = (size_t)snprintf(json, sizeof(json), PREFIX WEEK
                "],\"manual\":[%s", "");
            if (kind) {
                pos += (size_t)snprintf(json + pos, sizeof(json) - pos, "],\"skips\":[");
            }
            for (int i = 0; i < count; ++i) {
                pos += (size_t)snprintf(json + pos, sizeof(json) - pos, "%s%s",
                    i ? "," : "", entries[kind]);
            }
            pos += (size_t)snprintf(json + pos, sizeof(json) - pos, kind ? "]" STATE :
                "],\"skips\":[]" STATE);
            memset(&c, 0x5a, sizeof(c));
            before = c;
            assert(nova_quiet_parse(&c, json, pos, "board") == (count == limit ? 0 : -1));
            if (count != limit) {
                assert(!memcmp(&c, &before, sizeof(c)));
            } else {
                uint8_t bytes[NOVA_QUIET_ENCODED_MAX];
                nova_quiet_config decoded;
                int n = nova_quiet_encode(&c, bytes, sizeof(bytes));
                assert(n > 0);
                assert(nova_quiet_decode(&decoded, bytes, (size_t)n) == 0);
                assert(!memcmp(&c, &decoded, sizeof(c)));
            }
        }
    }
    for (int count = 20; count <= 21; ++count) {
        size_t pos = (size_t)snprintf(json, sizeof(json), PREFIX);
        for (int i = 0; i < count; ++i) {
            pos += (size_t)snprintf(json + pos, sizeof(json) - pos,
                "%s{\"id\":\"%d\",\"name\":\"x\",\"days\":[1],\"start\":\"00:00\","
                "\"end\":\"07:30\",\"devices\":[\"all\"],\"enabled\":true}", i ? "," : "", i);
        }
        pos += (size_t)snprintf(json + pos, sizeof(json) - pos,
            "],\"manual\":[],\"skips\":[]" STATE);
        memset(&c, 0x5a, sizeof(c));
        before = c;
        assert(nova_quiet_parse(&c, json, pos, "board") == (count == 20 ? 0 : -1));
        if (count == 21) {
            assert(!memcmp(&c, &before, sizeof(c)));
        }
    }
    static const char *bad[] = {
        PREFIX "{\"id\":\"a\",\"name\":\"x\",\"days\":[1,1],\"start\":\"00:00\","
            "\"end\":\"07:30\",\"devices\":[\"all\"],\"enabled\":true}],"
            "\"manual\":[],\"skips\":[]" STATE,
        PREFIX "{\"id\":\"a\",\"name\":\"x\",\"days\":[1],\"start\":\"24:00\","
            "\"end\":\"07:30\",\"devices\":[\"all\"],\"enabled\":true}],"
            "\"manual\":[],\"skips\":[]" STATE,
        PREFIX WEEK "],\"manual\":[{\"target\":\"unknown\",\"on\":true}],\"skips\":[]" STATE,
        PREFIX WEEK "],\"manual\":[],\"skips\":[],\"state\":{\"active\":true,"
            "\"source\":\"unknown\"},\"revision\":1}",
        PREFIX WEEK "],\"manual\":[],\"skips\":[],\"state\":{\"active\":true,"
            "\"source\":\"none\"},\"revision\":1.5}"
    };
    for (size_t i = 0; i < sizeof(bad) / sizeof(bad[0]); ++i) {
        memset(&c, 0x5a, sizeof(c));
        before = c;
        assert(nova_quiet_parse(&c, bad[i], strlen(bad[i]), "board") == -1);
        assert(!memcmp(&c, &before, sizeof(c)));
    }
}

int main(void)
{
    test_message();
    test_windows();
    test_rules();
    test_invalid_and_binary();
    test_limits();
    puts("quiet tests passed");
    return 0;
}
