#ifndef UI_ADDRESS_POLICY_H
#define UI_ADDRESS_POLICY_H
#include <stddef.h>
#include <stdint.h>
typedef enum { ADDRESS_LAN, ADDRESS_TUNNEL, ADDRESS_OTHER } address_kind;
typedef struct {
    size_t cursor;
    int has_lan, has_tunnel, connected_tunnel, probe_stage, prefer_lan;
    int probe_lan_pending, probe_index;
    uint64_t deadline;
} address_policy;
size_t address_probe_next(size_t *cursor, size_t count);
address_kind address_classify(const char *host_port);
void address_policy_network(address_policy *p, uint64_t now);
size_t address_policy_next(address_policy *p, const char *const *addresses, size_t count);
void address_policy_connected(address_policy *p, address_kind kind, uint64_t now);
void address_policy_failed(address_policy *p, address_kind kind, uint64_t now);
int address_policy_probe_due(address_policy *p, uint64_t now);
void address_policy_probe(address_policy *p, int reachable_index, uint64_t now);
#endif
