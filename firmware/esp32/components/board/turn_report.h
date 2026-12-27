#pragma once

#include <stdbool.h>
#include <stddef.h>
#include <stdint.h>
#include "nova/endpoint.h"

bool turn_report_active(void);
void turn_report_discard(void);
void turn_report_begin(int wake, unsigned mean, size_t preroll_total);
void turn_report_preroll(const int16_t *samples, size_t count);
void turn_report_sent(size_t count);
void turn_report_end(const char *reason, const nova_endpoint_stats *stats);
void turn_report_emit(const char *line);
