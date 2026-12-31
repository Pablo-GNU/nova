#include "nova/zone.h"
#include "json_internal.h"
#include <string.h>

#define JSON_LIMIT 262144

static int digit(char c) { return c >= '0' && c <= '9'; }
static int letter(char c) { return (c >= 'A' && c <= 'Z') || (c >= 'a' && c <= 'z'); }

static int name(const char **p)
{
    const char *s = *p;
    int count = 0;
    if (*s == '<') {
        ++s;
        while (letter(*s) || digit(*s) || *s == '+' || *s == '-') { ++s; ++count; }
        if (*s != '>') return 0;
        ++s;
    } else {
        while (letter(*s)) { ++s; ++count; }
    }
    if (count < 3) return 0;
    *p = s;
    return 1;
}

static int number(const char **p, int max_digits, int min, int max)
{
    const char *s = *p;
    int n = 0, count = 0;
    while (digit(*s) && count < max_digits) { n = n * 10 + (*s++ - '0'); ++count; }
    if (!count || digit(*s) || n < min || n > max) return 0;
    *p = s;
    return 1;
}

static int offset(const char **p, int max_hour)
{
    const char *s = *p;
    if (*s == '+' || *s == '-') ++s;
    if (!number(&s, max_hour == 24 ? 2 : 3, 0, max_hour)) return 0;
    for (int i = 0; i < 2 && *s == ':'; ++i) {
        ++s;
        if (!digit(s[0]) || !digit(s[1]) || (s[0] - '0') * 10 + s[1] - '0' > 59) return 0;
        s += 2;
    }
    *p = s;
    return 1;
}

static int date_rule(const char **p)
{
    const char *s = *p;
    if (*s == 'M') {
        ++s;
        if (!number(&s, 2, 1, 12) || *s++ != '.' ||
            !number(&s, 1, 1, 5) || *s++ != '.' || !number(&s, 1, 0, 6)) return 0;
    } else if (*s == 'J') {
        ++s;
        if (!number(&s, 3, 1, 365)) return 0;
    } else if (!number(&s, 3, 0, 365)) return 0;
    if (*s == '/') { ++s; if (!offset(&s, 167)) return 0; }
    *p = s;
    return 1;
}

int nova_zone_valid(const char *rule)
{
    const char *s = rule;
    size_t len = 0;
    if (!s) return 0;
    while (s[len] && len <= NOVA_ZONE_RULE_MAX) {
        if ((unsigned char)s[len] < 0x20 || (unsigned char)s[len] > 0x7e) return 0;
        ++len;
    }
    if (len < 4 || len > NOVA_ZONE_RULE_MAX || !name(&s) || !offset(&s, 24)) return 0;
    if (!*s) return 1;
    if (!name(&s)) return 0;
    if (*s && *s != ',' && !offset(&s, 24)) return 0;
    if (!*s) return 1;
    if (*s++ != ',' || !date_rule(&s) || *s++ != ',' || !date_rule(&s)) return 0;
    return !*s;
}

nova_zone_action nova_zone_decide(const char *current, const char *rule, int stored)
{
    nova_zone_action action = {0, 0};
    if (!current || !nova_zone_valid(rule)) return action;
    action.apply = strcmp(current, rule) != 0;
    action.save = action.apply || !stored;
    return action;
}

int nova_zone_from_message(char out[NOVA_ZONE_RULE_MAX + 1], const char *json, size_t len)
{
    cJSON *root;
    const cJSON *snapshot, *value;
    int result = -1;
    if (!out || !json || len > JSON_LIMIT) return -1;
    root = nova_json_parse_object(json, len);
    if (!root) return -1;
    snapshot = nova_json_message_snapshot(root);
    if (!nova_json_object_valid(snapshot)) goto done;
    value = cJSON_GetObjectItemCaseSensitive(snapshot, "tz_posix");
    if (!value) result = 0;
    else if (cJSON_IsString(value) && value->valuestring && !(value->type & NOVA_EMBEDDED_NUL) && nova_zone_valid(value->valuestring)) {
        const char *src = value->valuestring;
        char *dst = out;
        while (*src) {
            if (src[0] == '/' && src[1] == '-') {
                /* newlib scans hours unsigned: clamp negative transitions to midnight.
                 * For Nuuk this shifts each transition by one hour twice a year. */
                *dst++ = '/'; *dst++ = '0';
                src += 2;
                while (digit(*src) || *src == ':') ++src;
            } else *dst++ = *src++;
        }
        *dst = '\0';
        result = 1;
    }
done:
    cJSON_Delete(root);
    return result;
}
