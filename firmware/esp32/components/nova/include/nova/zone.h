#ifndef NOVA_ZONE_H
#define NOVA_ZONE_H

#include <stddef.h>

#define NOVA_ZONE_RULE_MAX 48

typedef struct { int apply; int save; } nova_zone_action;
nova_zone_action nova_zone_decide(const char *current, const char *rule, int stored);
int nova_zone_valid(const char *rule);
int nova_zone_from_message(char out[NOVA_ZONE_RULE_MAX + 1], const char *json, size_t len);

#endif
