#ifndef NOVA_JSON_INTERNAL_H
#define NOVA_JSON_INTERNAL_H

#include <stddef.h>
#include "cJSON.h"

#define NOVA_EMBEDDED_NUL 0x10000

cJSON *nova_json_parse_object(const char *json, size_t len);

#endif
