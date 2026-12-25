#ifndef NOVA_PAIR_TLS_INTERNAL_H
#define NOVA_PAIR_TLS_INTERNAL_H

#ifdef NOVA_PAIR_TEST_HOOKS
void nova_pair_test_commit_ready(void *io);
#endif

#ifndef NOVA_PAIR_STEP_MS
#define NOVA_PAIR_STEP_MS 10000u
#endif
#ifndef NOVA_PAIR_TOTAL_MS
#define NOVA_PAIR_TOTAL_MS 30000u
#endif

#endif
