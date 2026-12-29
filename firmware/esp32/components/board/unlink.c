#include "unlink.h"
#include "identity_store.h"
#include "ui/record.h"

static int gone(unsigned type)
{
    int present = identity_store_present(type);
    if (present < 0) return 0;
    if (!present) return 1;
    int erased = identity_store_erase(type);
    return identity_store_present(type) == 0 && erased == IDENTITY_OK;
}

int unlink_leftovers(void)
{
    int done = 1;
    done &= gone(RECORD_BOUND);
    done &= gone(IDENTITY_PENDING);
    done &= gone(IDENTITY_TRUST);
    return done;
}

int unlink_nova_gone(int unlinked)
{
    /* A needless restart on a read error is safer than missing one. */
    return unlinked || identity_store_present(RECORD_KEY) != 1;
}

int unlink_nova(void)
{
    if (!gone(RECORD_KEY)) return 0;
    return unlink_leftovers();
}
