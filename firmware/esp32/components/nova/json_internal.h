#ifndef NOVA_JSON_INTERNAL_H
#define NOVA_JSON_INTERNAL_H

#include <stddef.h>
#include "cJSON.h"

#define NOVA_EMBEDDED_NUL 0x10000

int nova_json_object_valid(const cJSON *object);
const cJSON *nova_json_message_snapshot(const cJSON *root);
cJSON *nova_json_parse_object(const char *json, size_t len);
cJSON *nova_json_parse_object_depth(const char *json, size_t len, unsigned max_depth);

#endif
