#ifndef BOARD_WAKE_SERVICE_H
#define BOARD_WAKE_SERVICE_H

#include <stdbool.h>
#include "nova_wake.h"

bool nova_wake_service_start(void);
void nova_wake_service_facts(const nova_wake_facts *facts);

#endif
