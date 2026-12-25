#include "nova/proto.h"
#include <stdio.h>

int main(void) {
    char out[2048]; int n;
    nova_env_t env = { 1234, {0,1,2,3,4,5,6,7,8,9}, "esp-node", "req-1" };
#define EMIT(expr) do { n = (expr); if (n < 0 || puts(out) == EOF) return 1; } while (0)
    EMIT(nova_build_hello(out, sizeof out, &env, "1.2.3", 13));
    EMIT(nova_build_heartbeat(out, sizeof out, &env, 9876543210ULL));
    EMIT(nova_build_voice_set(out, sizeof out, &env, true));
    EMIT(nova_build_listen_start(out, sizeof out, &env, 30000));
    EMIT(nova_build_listen_cancel(out, sizeof out, &env, 100));
    EMIT(nova_build_speak_cancel(out, sizeof out, &env, 101));
    EMIT(nova_build_speak_done(out, sizeof out, &env, 102));
    return 0;
}
