#include "nova/quiet.h"
#include "json_internal.h"
#include <math.h>
#include <string.h>

#define JSON_LIMIT 262144

static const cJSON *field(const cJSON *object, const char *name)
{
    return cJSON_GetObjectItemCaseSensitive(object, name);
}

int nova_json_object_valid(const cJSON *object)
{
    const cJSON *a;
    const cJSON *b;
    if (!cJSON_IsObject(object) || (object->type & NOVA_EMBEDDED_NUL)) {
        return 0;
    }
    cJSON_ArrayForEach(a, object) {
        for (b = a->next; b; b = b->next) {
            if (!strcmp(a->string, b->string)) {
                return 0;
            }
        }
    }
    return 1;
}

#define object_valid nova_json_object_valid

const cJSON *nova_json_message_snapshot(const cJSON *root)
{
    const cJSON *payload = field(root, "payload");
    return object_valid(payload) ? field(payload, "snapshot") : NULL;
}

static const char *string_value(const cJSON *value, size_t max)
{
    if (!cJSON_IsString(value) || !value->valuestring ||
        (value->type & NOVA_EMBEDDED_NUL) || strlen(value->valuestring) > max) {
        return NULL;
    }
    return value->valuestring;
}

static int valid_name(const cJSON *value)
{
    const char *s = string_value(value, 240);
    size_t count = 0;
    if (!s) {
        return 0;
    }
    for (const unsigned char *p = (const unsigned char *)s; *p; ++p) {
        if ((*p & 0xc0) != 0x80) {
            ++count;
        }
        if (*p < 0x20 || *p == 0x7f) {
            return 0;
        }
    }
    return count >= 1 && count <= 60;
}

static int number(const cJSON *value, uint64_t *out)
{
    double n;
    if (!cJSON_IsNumber(value)) {
        return -1;
    }
    n = value->valuedouble;
    if (!isfinite(n) || n < 0 || n > 9007199254740992.0 || floor(n) != n) {
        return -1;
    }
    *out = (uint64_t)n;
    return 0;
}

static int boolean(const cJSON *value, uint8_t *out)
{
    if (!cJSON_IsBool(value)) {
        return -1;
    }
    *out = cJSON_IsTrue(value) ? 1 : 0;
    return 0;
}

/* Returns -1 for malformed target, otherwise whether it selects this terminal. */
static int target(const cJSON *value, const char *device)
{
    const char *s;
    const cJSON *v;
    if (cJSON_IsString(value)) {
        s = string_value(value, 64);
        return s && !strcmp(s, "all") ? 1 : -1;
    }
    if (!object_valid(value) || cJSON_GetArraySize(value) != 1) {
        return -1;
    }
    v = field(value, "kind");
    if (v) {
        s = string_value(v, 64);
        if (!s || (strcmp(s, "terminal") && strcmp(s, "phone") && strcmp(s, "desktop"))) {
            return -1;
        }
        return !strcmp(s, "terminal");
    }
    s = string_value(field(value, "device"), 64);
    if (!s || !*s) {
        return -1;
    }
    return !strcmp(s, device);
}

static int clock_minutes(const cJSON *value, uint16_t *out)
{
    const char *s = string_value(value, 5);
    int hour;
    int minute;
    if (!s || strlen(s) != 5 || s[2] != ':' || s[0] < '0' || s[0] > '9' ||
        s[1] < '0' || s[1] > '9' || s[3] < '0' || s[3] > '9' ||
        s[4] < '0' || s[4] > '9') {
        return -1;
    }
    hour = (s[0] - '0') * 10 + s[1] - '0';
    minute = (s[3] - '0') * 10 + s[4] - '0';
    if (hour > 23 || minute > 59) {
        return -1;
    }
    *out = (uint16_t)(hour * 60 + minute);
    return 0;
}

static int schedule_parse(nova_quiet_schedule *schedule, const cJSON *object, const char *device)
{
    const cJSON *item;
    const cJSON *array;
    const char *id;
    uint64_t day;
    if (!object_valid(object)) {
        return -1;
    }
    id = string_value(field(object, "id"), 16);
    if (!id || !*id || !valid_name(field(object, "name")) ||
        clock_minutes(field(object, "start"), &schedule->start) ||
        clock_minutes(field(object, "end"), &schedule->end) || schedule->start == schedule->end ||
        boolean(field(object, "enabled"), &schedule->enabled)) {
        return -1;
    }
    memcpy(schedule->id, id, strlen(id) + 1);
    array = field(object, "days");
    if (!cJSON_IsArray(array) || cJSON_GetArraySize(array) < 1 || cJSON_GetArraySize(array) > 7) {
        return -1;
    }
    cJSON_ArrayForEach(item, array) {
        if (number(item, &day) || day < 1 || day > 7 || (schedule->days & (1u << (day - 1)))) {
            return -1;
        }
        schedule->days |= (uint8_t)(1u << (day - 1));
    }
    array = field(object, "devices");
    if (!cJSON_IsArray(array) || cJSON_GetArraySize(array) < 1 || cJSON_GetArraySize(array) > 50) {
        return -1;
    }
    cJSON_ArrayForEach(item, array) {
        int match = target(item, device);
        if (match < 0) {
            return -1;
        }
        schedule->applies |= (uint8_t)match;
    }
    return 0;
}

static int quiet_from_object(nova_quiet_config *out, const cJSON *root, const char *device_id)
{
    nova_quiet_config next = {0};
    const cJSON *array;
    const cJSON *item;
    const cJSON *state;
    const char *s;
    uint64_t n;
    if (!object_valid(root)) {
        return -1;
    }
    if (number(field(root, "version"), &n) || n != 1 ||
        !(s = string_value(field(root, "tz"), 64)) || !*s ||
        number(field(root, "revision"), &next.revision)) {
        goto fail;
    }
    array = field(root, "schedules");
    if (!cJSON_IsArray(array) || cJSON_GetArraySize(array) > NOVA_QUIET_SCHEDULES) {
        goto fail;
    }
    cJSON_ArrayForEach(item, array) {
        nova_quiet_schedule *schedule = &next.schedules[next.schedule_count];
        if (schedule_parse(schedule, item, device_id)) {
            goto fail;
        }
        for (unsigned i = 0; i < next.schedule_count; ++i) {
            if (!strcmp(schedule->id, next.schedules[i].id)) {
                goto fail;
            }
        }
        ++next.schedule_count;
    }
    array = field(root, "manual");
    if (!cJSON_IsArray(array) || cJSON_GetArraySize(array) > 50) {
        goto fail;
    }
    cJSON_ArrayForEach(item, array) {
        uint8_t on;
        int match;
        if (!object_valid(item) || boolean(field(item, "on"), &on) ||
            (match = target(field(item, "target"), device_id)) < 0) {
            goto fail;
        }
        if (match) {
            next.manual_on = on;
        }
    }
    array = field(root, "skips");
    if (!cJSON_IsArray(array) || cJSON_GetArraySize(array) > NOVA_QUIET_SKIPS) {
        goto fail;
    }
    cJSON_ArrayForEach(item, array) {
        int match;
        uint64_t until;
        if (!object_valid(item) || !(s = string_value(field(item, "schedule_id"), 64)) || !*s ||
            number(field(item, "until_ms"), &until) ||
            (match = target(field(item, "target"), device_id)) < 0) {
            goto fail;
        }
        if (match) {
            for (unsigned i = 0; i < next.schedule_count; ++i) {
                if (!strcmp(s, next.schedules[i].id)) {
                    next.skips[next.skip_count].schedule_index = (uint8_t)i;
                    next.skips[next.skip_count].until_ms = until;
                    ++next.skip_count;
                    break;
                }
            }
        }
    }
    state = field(root, "state");
    if (!object_valid(state) || boolean(field(state, "active"), &next.state_active)) {
        goto fail;
    }
    s = string_value(field(state, "source"), 16);
    if (!s || (strcmp(s, "manual") && strcmp(s, "schedule") && strcmp(s, "none"))) {
        goto fail;
    }
    item = field(state, "schedule_name");
    if (item && !cJSON_IsNull(item) && !valid_name(item)) {
        goto fail;
    }
    item = field(state, "until_ms");
    if (item && !cJSON_IsNull(item) && number(item, &next.state_until_ms)) {
        goto fail;
    }
    *out = next;
    return 0;
fail:
    return -1;
}

static int quiet_parse_text(nova_quiet_config *out, const char *json, size_t len,
    const char *device_id, int envelope)
{
    cJSON *root;
    const cJSON *snapshot;
    int result;
    if (!out || !json || !device_id || !*device_id || len > JSON_LIMIT) {
        return -1;
    }
    root = nova_json_parse_object(json, len);
    if (!root) {
        return -1;
    }
    snapshot = root;
    if (envelope) {
        snapshot = nova_json_message_snapshot(root);
    }
    result = quiet_from_object(out, snapshot, device_id);
    cJSON_Delete(root);
    return result;
}

int nova_quiet_parse(nova_quiet_config *out, const char *json, size_t len, const char *device_id)
{
    return quiet_parse_text(out, json, len, device_id, 0);
}

int nova_quiet_from_message(nova_quiet_config *out, const char *json, size_t len,
    const char *device_id)
{
    return quiet_parse_text(out, json, len, device_id, 1);
}

int nova_quiet_active(const nova_quiet_config *config, int weekday, int minute, uint64_t now_ms)
{
    if (!config || weekday < 1 || weekday > 7 || minute < 0 || minute > 1439 ||
        config->schedule_count > NOVA_QUIET_SCHEDULES || config->skip_count > NOVA_QUIET_SKIPS) {
        return 0;
    }
    if (config->manual_on) {
        return 1;
    }
    for (unsigned i = 0; i < config->schedule_count; ++i) {
        const nova_quiet_schedule *s = &config->schedules[i];
        int day = weekday;
        int inside;
        if (!s->enabled || !s->applies) {
            continue;
        }
        if (s->end > s->start) {
            inside = minute >= s->start && minute < s->end;
        } else {
            inside = minute >= s->start || minute < s->end;
            if (minute < s->end) {
                day = weekday == 1 ? 7 : weekday - 1;
            }
        }
        if (!inside || !(s->days & (1u << (day - 1)))) {
            continue;
        }
        int skipped = 0;
        for (unsigned j = 0; j < config->skip_count; ++j) {
            if (config->skips[j].schedule_index == i && config->skips[j].until_ms > now_ms) {
                skipped = 1;
                break;
            }
        }
        if (!skipped) {
            return 1;
        }
    }
    return 0;
}

int nova_quiet_now(const nova_quiet_config *config, int connected, int weekday, int minute,
    uint64_t now_ms)
{
    if (!config) {
        return 0;
    }
    return connected ? !!config->state_active : nova_quiet_active(config, weekday, minute, now_ms);
}

static uint32_t crc32(const uint8_t *data, size_t len)
{
    uint32_t crc = UINT32_MAX;
    for (size_t i = 0; i < len; ++i) {
        crc ^= data[i];
        for (int j = 0; j < 8; ++j) {
            crc = (crc >> 1) ^ (UINT32_C(0xedb88320) & (uint32_t)-(int32_t)(crc & 1));
        }
    }
    return ~crc;
}

static void put(uint8_t *out, size_t *pos, uint64_t value, unsigned count)
{
    for (unsigned i = 0; i < count; ++i) {
        out[(*pos)++] = (uint8_t)(value >> (i * 8));
    }
}

static uint64_t get(const uint8_t *data, size_t *pos, unsigned count)
{
    uint64_t value = 0;
    for (unsigned i = 0; i < count; ++i) {
        value |= (uint64_t)data[(*pos)++] << (i * 8);
    }
    return value;
}

static int valid_config(const nova_quiet_config *c)
{
    if (c->schedule_count > NOVA_QUIET_SCHEDULES || c->skip_count > NOVA_QUIET_SKIPS ||
        c->manual_on > 1 || c->state_active > 1) {
        return 0;
    }
    for (unsigned i = 0; i < c->schedule_count; ++i) {
        const nova_quiet_schedule *s = &c->schedules[i];
        if (!s->id[0] || !memchr(s->id, 0, sizeof(s->id)) || !s->days || (s->days & 128) ||
            s->start >= 1440 || s->end >= 1440 || s->start == s->end ||
            s->applies > 1 || s->enabled > 1) {
            return 0;
        }
        for (unsigned j = 0; j < i; ++j) {
            if (!strcmp(s->id, c->schedules[j].id)) {
                return 0;
            }
        }
    }
    for (unsigned i = 0; i < c->skip_count; ++i) {
        if (c->skips[i].schedule_index >= c->schedule_count) {
            return 0;
        }
    }
    return 1;
}

int nova_quiet_encode(const nova_quiet_config *config, uint8_t *out, size_t capacity)
{
    size_t pos = 0;
    size_t len;
    if (!config || !out || !valid_config(config)) {
        return -1;
    }
    len = 25 + (size_t)config->schedule_count * 23 + (size_t)config->skip_count * 9;
    if (capacity < len || len > NOVA_QUIET_ENCODED_MAX) {
        return -1;
    }
    put(out, &pos, 1, 1);
    put(out, &pos, config->schedule_count, 1);
    put(out, &pos, config->skip_count, 1);
    put(out, &pos, config->manual_on, 1);
    put(out, &pos, config->state_active, 1);
    put(out, &pos, config->revision, 8);
    put(out, &pos, config->state_until_ms, 8);
    for (unsigned i = 0; i < config->schedule_count; ++i) {
        const nova_quiet_schedule *s = &config->schedules[i];
        size_t id_len = strlen(s->id);
        memset(out + pos, 0, 17);
        memcpy(out + pos, s->id, id_len);
        pos += 17;
        put(out, &pos, s->days, 1);
        put(out, &pos, s->start, 2);
        put(out, &pos, s->end, 2);
        put(out, &pos, s->applies | (s->enabled << 1), 1);
    }
    for (unsigned i = 0; i < config->skip_count; ++i) {
        put(out, &pos, config->skips[i].schedule_index, 1);
        put(out, &pos, config->skips[i].until_ms, 8);
    }
    uint32_t crc = crc32(out, pos);
    put(out, &pos, crc, 4);
    return (int)pos;
}

int nova_quiet_decode(nova_quiet_config *out, const uint8_t *data, size_t len)
{
    nova_quiet_config next = {0};
    size_t pos = 0;
    uint64_t flags;
    if (!out || !data || len < 25 || len > NOVA_QUIET_ENCODED_MAX || data[0] != 1 ||
        data[1] > NOVA_QUIET_SCHEDULES || data[2] > NOVA_QUIET_SKIPS ||
        len != 25 + (size_t)data[1] * 23 + (size_t)data[2] * 9) {
        return -1;
    }
    size_t crc_pos = len - 4;
    if (get(data, &crc_pos, 4) != crc32(data, len - 4)) {
        return -1;
    }
    ++pos;
    next.schedule_count = (uint8_t)get(data, &pos, 1);
    next.skip_count = (uint8_t)get(data, &pos, 1);
    next.manual_on = (uint8_t)get(data, &pos, 1);
    next.state_active = (uint8_t)get(data, &pos, 1);
    next.revision = get(data, &pos, 8);
    next.state_until_ms = get(data, &pos, 8);
    for (unsigned i = 0; i < next.schedule_count; ++i) {
        nova_quiet_schedule *s = &next.schedules[i];
        memcpy(s->id, data + pos, 17);
        pos += 17;
        s->days = (uint8_t)get(data, &pos, 1);
        s->start = (uint16_t)get(data, &pos, 2);
        s->end = (uint16_t)get(data, &pos, 2);
        flags = get(data, &pos, 1);
        if (flags > 3) {
            return -1;
        }
        s->applies = (uint8_t)(flags & 1);
        s->enabled = (uint8_t)(flags >> 1);
    }
    for (unsigned i = 0; i < next.skip_count; ++i) {
        next.skips[i].schedule_index = (uint8_t)get(data, &pos, 1);
        next.skips[i].until_ms = get(data, &pos, 8);
    }
    if (!valid_config(&next)) {
        return -1;
    }
    *out = next;
    return 0;
}
