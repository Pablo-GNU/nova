#include "ui/address_policy.h"
#include <string.h>

size_t address_probe_next(size_t *cursor, size_t count)
{
    if (!count) return 0;
    size_t index = *cursor % count;
    *cursor = (index + 1) % count;
    return index;
}

address_kind address_classify(const char *s)
{
    unsigned octets[4] = {0};
    if (!s) return ADDRESS_OTHER;
    for (unsigned i = 0; i < 4; ++i) {
        unsigned digits = 0;
        while (*s >= '0' && *s <= '9') {
            if (++digits > 3) return ADDRESS_OTHER;
            octets[i] = octets[i] * 10 + (unsigned)(*s++ - '0');
        }
        if (!digits || octets[i] > 255) return ADDRESS_OTHER;
        if (i < 3 && *s++ != '.') return ADDRESS_OTHER;
    }
    if (*s != ':') return ADDRESS_OTHER;
    if (octets[0] == 10 || (octets[0] == 172 && octets[1] >= 16 && octets[1] <= 31) ||
        (octets[0] == 192 && octets[1] == 168)) return ADDRESS_LAN;
    if (octets[0] == 100 && octets[1] >= 64 && octets[1] <= 127) return ADDRESS_TUNNEL;
    return ADDRESS_OTHER;
}

void address_policy_network(address_policy *p, uint64_t now)
{
    (void)now;
    memset(p, 0, sizeof(*p));
}

size_t address_policy_next(address_policy *p, const char *const *a, size_t count)
{
    if (!count) return 0;
    p->has_lan = p->has_tunnel = 0;
    for (size_t i = 0; i < count; ++i) {
        address_kind kind = address_classify(a[i]);
        p->has_lan |= kind == ADDRESS_LAN;
        p->has_tunnel |= kind == ADDRESS_TUNNEL;
    }
    if (p->prefer_lan > 0) {
        p->prefer_lan = 0;
        if (p->probe_index >= 0 && (size_t)p->probe_index < count &&
            address_classify(a[p->probe_index]) == ADDRESS_LAN) return (size_t)p->probe_index;
        p->probe_lan_pending = 0;
    } else if (p->prefer_lan < 0) {
        p->prefer_lan = 0;
        for (size_t i = 0; i < count; ++i) if (address_classify(a[i]) == ADDRESS_TUNNEL) return i;
    }
    size_t rank = p->cursor++ % count;
    const address_kind order[] = {ADDRESS_LAN, ADDRESS_OTHER, ADDRESS_TUNNEL};
    for (size_t group = 0; group < 3; ++group) {
        for (size_t i = 0; i < count; ++i) {
            if (address_classify(a[i]) != order[group]) continue;
            if (!rank--) return i;
        }
    }
    return 0;
}

void address_policy_connected(address_policy *p, address_kind kind, uint64_t now)
{
    static const uint64_t intervals[] = {60000, 120000, 300000, 600000};
    p->cursor = 0;
    p->probe_lan_pending = 0;
    p->connected_tunnel = kind == ADDRESS_TUNNEL;
    if (p->connected_tunnel) {
        unsigned stage = (unsigned)p->probe_stage;
        if (stage > 3) stage = 3;
        p->deadline = now + intervals[stage];
    }
}

void address_policy_failed(address_policy *p, address_kind kind, uint64_t now)
{
    (void)now;
    if (kind == ADDRESS_LAN && p->probe_lan_pending) {
        p->probe_lan_pending = 0;
        if (p->has_tunnel) p->prefer_lan = -1;
    }
}

int address_policy_probe_due(address_policy *p, uint64_t now)
{
    return p->connected_tunnel && p->has_lan && p->has_tunnel && p->deadline && now >= p->deadline;
}

void address_policy_probe(address_policy *p, int reachable_index, uint64_t now)
{
    static const uint64_t intervals[] = {120000, 300000, 600000};
    unsigned stage = (unsigned)p->probe_stage;
    if (stage > 2) stage = 2;
    p->deadline = now + intervals[stage];
    if (p->probe_stage < 3) ++p->probe_stage;
    p->probe_lan_pending = reachable_index >= 0;
    if (reachable_index >= 0) {
        p->probe_index = reachable_index;
        p->prefer_lan = 1;
    }
}
