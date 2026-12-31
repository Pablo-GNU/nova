SHELL = /bin/bash
CC = gcc
CFLAGS = -std=c11 -Wall -Wextra -Werror -g -fsanitize=address,undefined -fno-omit-frame-pointer
CJSON_DIR ?= ../../../target/esp-spike/esp-idf/components/json/cJSON
WOLFSSL_DIR ?= ../../../target/esp-spike/wolfssl
WOLFSSL_BUILD ?= ../../../target/esp-spike/build
INCLUDES = -I../components/nova/include -I$(CJSON_DIR)
export PATH := $(HOME)/.cargo/bin:$(PATH)
export CARGO_BUILD_JOBS = 2

.PHONY: test interop test-board-config

BOARD_DIR = build/board-config
BOARD_FREERTOS = ../../../target/esp-spike/esp-idf/components/freertos/FreeRTOS-Kernel/include/freertos
BOARD_FLAGS = -std=gnu11 -g -O1 -fPIC -fsanitize=address,undefined -fno-omit-frame-pointer \
	-Wno-deprecated-declarations \
	-DWOLFSSL_USER_SETTINGS -I../components/wolfssl -I$(WOLFSSL_DIR) -I$(BOARD_FREERTOS) \
	-include board_override.h
# Match components/wolfssl/CMakeLists.txt; the five Espressif hardware sources are not host code.
BOARD_CRYPT = hmac hash kdf random sha256 sp_int aes sha sha512 sha3 logging wc_port error \
	wc_encrypt signature wolfmath memory dh asn coding poly1305 pwdbased pkcs12 chacha \
	chacha20_poly1305 integer wc_mldsa wc_mlkem wc_mlkem_poly
BOARD_TLS = internal wolfio keys ssl ocsp tls tls13
BOARD_OBJECTS = $(addprefix $(BOARD_DIR)/crypt_,$(addsuffix .o,$(BOARD_CRYPT))) \
	$(addprefix $(BOARD_DIR)/tls_,$(addsuffix .o,$(BOARD_TLS))) $(BOARD_DIR)/marker.o
BOARD_LIB = $(BOARD_DIR)/libwolfssl_board.so
BOARD_TESTS = $(addprefix $(BOARD_DIR)/test_,bundle renewal_reply renewer server_cert identity pair_tls session_tls)

# Only the host's 64-bit GMULT branch uses potentially unaligned word64 loads;
# ESP32 uses the 32-bit branch. Keep all other checks enabled for this object.
$(BOARD_DIR)/crypt_aes.o: $(WOLFSSL_DIR)/wolfcrypt/src/aes.c board_override.h ../components/wolfssl/user_settings.h Makefile
	mkdir -p $(BOARD_DIR)
	$(CC) $(BOARD_FLAGS) -fno-sanitize=alignment -c $< -o $@

$(BOARD_DIR)/crypt_%.o: $(WOLFSSL_DIR)/wolfcrypt/src/%.c board_override.h ../components/wolfssl/user_settings.h
	mkdir -p $(BOARD_DIR)
	$(CC) $(BOARD_FLAGS) -c $< -o $@

$(BOARD_DIR)/tls_%.o: $(WOLFSSL_DIR)/src/%.c board_override.h ../components/wolfssl/user_settings.h
	mkdir -p $(BOARD_DIR)
	$(CC) $(BOARD_FLAGS) -c $< -o $@

$(BOARD_DIR)/marker.o: board_marker.c board_override.h ../components/wolfssl/user_settings.h
	mkdir -p $(BOARD_DIR)
	$(CC) $(BOARD_FLAGS) -c $< -o $@

$(BOARD_LIB): $(BOARD_OBJECTS)
	$(CC) -shared -fsanitize=address,undefined -Wl,-soname,libwolfssl_board.so $^ -o $@

$(BOARD_DIR)/test_bundle: test_bundle.c ../components/nova/bundle.c ../components/nova/parse.c $(CJSON_DIR)/cJSON.c board_guard.c $(BOARD_LIB)
	$(CC) $(CFLAGS) $(BOARD_FLAGS) $(INCLUDES) $(filter %.c,$^) $(BOARD_LIB) -Wl,-rpath,$(abspath $(BOARD_DIR)) -lm -o $@

$(BOARD_DIR)/test_renewal_reply: test_renewal_reply.c ../components/nova/renewal_reply.c ../components/nova/pairing.c ../components/nova/identity.c ../components/nova/proto.c ../components/nova/bundle.c ../components/nova/parse.c $(CJSON_DIR)/cJSON.c board_guard.c $(BOARD_LIB)
	$(CC) $(CFLAGS) $(BOARD_FLAGS) $(INCLUDES) $(filter %.c,$^) $(BOARD_LIB) -Wl,-rpath,$(abspath $(BOARD_DIR)) -lm -o $@

$(BOARD_DIR)/test_renewer: ../components/nova/include/nova/renewer.h test_renewer.c ../components/nova/renewer.c ../components/nova/renewal.c ../components/nova/renewal_reply.c ../components/nova/identity.c ../components/nova/proto.c ../components/nova/bundle.c ../components/nova/parse.c $(CJSON_DIR)/cJSON.c board_guard.c $(BOARD_LIB) interop/target/debug/renewer_fixture
	$(CC) $(CFLAGS) $(BOARD_FLAGS) $(INCLUDES) $(filter %.c,$^) $(BOARD_LIB) -Wl,-rpath,$(abspath $(BOARD_DIR)) -lm -o $@

$(BOARD_DIR)/test_server_cert: test_server_cert.c ../components/nova/server_cert.c ../components/nova/bundle.c ../components/nova/parse.c $(CJSON_DIR)/cJSON.c board_guard.c $(BOARD_LIB)
	$(CC) $(CFLAGS) $(BOARD_FLAGS) $(INCLUDES) $(filter %.c,$^) $(BOARD_LIB) -Wl,-rpath,$(abspath $(BOARD_DIR)) -lm -o $@

$(BOARD_DIR)/test_identity: test_identity.c ../components/nova/identity.c board_guard.c $(BOARD_LIB)
	$(CC) $(CFLAGS) $(BOARD_FLAGS) $(INCLUDES) $(filter %.c,$^) $(BOARD_LIB) -Wl,-rpath,$(abspath $(BOARD_DIR)) -o $@

$(BOARD_DIR)/test_pair_tls: test_pair_tls.c ../components/nova/pair_tls.c ../components/nova/tls_profile.c ../components/nova/pairing.c ../components/nova/identity.c ../components/nova/bundle.c ../components/nova/parse.c $(CJSON_DIR)/cJSON.c board_guard.c $(BOARD_LIB)
	$(CC) $(CFLAGS) $(BOARD_FLAGS) $(INCLUDES) $(filter %.c,$^) $(BOARD_LIB) -Wl,-rpath,$(abspath $(BOARD_DIR)) -lm -o $@

$(BOARD_DIR)/test_link: test_link.c ../components/nova/link.c ../components/nova/proto.c ../components/nova/parse.c $(CJSON_DIR)/cJSON.c Makefile
	mkdir -p $(BOARD_DIR)
	$(CC) $(CFLAGS) $(BOARD_FLAGS) $(INCLUDES) -DNOVA_LINK_TEST_ALLOC $(filter %.c,$^) -Wl,--wrap=calloc -lm -o $@

$(BOARD_DIR)/test_session_tls: test_session_tls.c ../components/nova/session_tls.c ../components/nova/ws.c ../components/nova/identity.c ../components/nova/tls_profile.c ../components/nova/server_cert.c ../components/nova/bundle.c ../components/nova/parse.c $(CJSON_DIR)/cJSON.c board_guard.c $(BOARD_LIB)
	$(CC) $(CFLAGS) $(BOARD_FLAGS) $(INCLUDES) $(filter %.c,$^) $(BOARD_LIB) -Wl,-rpath,$(abspath $(BOARD_DIR)) -lm -o $@

$(BOARD_DIR)/session_peer: session_peer.c ../components/nova/session_tls.c ../components/nova/ws.c ../components/nova/identity.c ../components/nova/tls_profile.c ../components/nova/server_cert.c ../components/nova/bundle.c ../components/nova/parse.c ../components/nova/proto.c $(CJSON_DIR)/cJSON.c board_guard.c $(BOARD_LIB)
	$(CC) $(CFLAGS) $(BOARD_FLAGS) $(INCLUDES) $(filter %.c,$^) $(BOARD_LIB) -Wl,-rpath,$(abspath $(BOARD_DIR)) -lm -o $@

$(BOARD_DIR)/link_peer: link_peer.c ../components/nova/link.c ../components/nova/session_tls.c ../components/nova/ws.c ../components/nova/identity.c ../components/nova/tls_profile.c ../components/nova/server_cert.c ../components/nova/bundle.c ../components/nova/parse.c ../components/nova/proto.c $(CJSON_DIR)/cJSON.c board_guard.c $(BOARD_LIB)
	$(CC) $(CFLAGS) $(BOARD_FLAGS) $(INCLUDES) $(filter %.c,$^) $(BOARD_LIB) -Wl,-rpath,$(abspath $(BOARD_DIR)) -lm -o $@

$(BOARD_DIR)/renew_peer: renew_peer.c ../components/nova/link.c ../components/nova/session_tls.c ../components/nova/ws.c ../components/nova/identity.c ../components/nova/tls_profile.c ../components/nova/server_cert.c ../components/nova/bundle.c ../components/nova/parse.c ../components/nova/proto.c $(CJSON_DIR)/cJSON.c ../components/nova/renewer.c ../components/nova/renewal.c ../components/nova/renewal_reply.c board_guard.c $(BOARD_LIB)
	$(CC) $(CFLAGS) $(BOARD_FLAGS) $(INCLUDES) $(filter %.c,$^) $(BOARD_LIB) -Wl,-rpath,$(abspath $(BOARD_DIR)) -lm -o $@

$(BOARD_DIR)/voice_peer: voice_peer.c ../components/nova/voice.c ../components/nova/endpoint.c ../components/nova/frame.c ../components/nova/link.c ../components/nova/session_tls.c ../components/nova/ws.c ../components/nova/identity.c ../components/nova/tls_profile.c ../components/nova/server_cert.c ../components/nova/bundle.c ../components/nova/parse.c ../components/nova/proto.c $(CJSON_DIR)/cJSON.c board_guard.c $(BOARD_LIB)
	$(CC) $(CFLAGS) $(BOARD_FLAGS) $(INCLUDES) -DNOVA_VOICE_PEER_HEAP $(filter %.c,$^) $(BOARD_LIB) -Wl,--wrap=calloc -Wl,-rpath,$(abspath $(BOARD_DIR)) -lm -o $@

$(BOARD_DIR)/pairing_peer: pairing_peer.c ../components/nova/pairing.c ../components/nova/identity.c ../components/nova/bundle.c ../components/nova/parse.c $(CJSON_DIR)/cJSON.c board_guard.c $(BOARD_LIB)
	$(CC) $(CFLAGS) $(BOARD_FLAGS) $(INCLUDES) $(filter %.c,$^) $(BOARD_LIB) -Wl,-rpath,$(abspath $(BOARD_DIR)) -lm -o $@

$(BOARD_DIR)/pair_server: pair_server.c ../components/nova/pair_tls.c ../components/nova/tls_profile.c ../components/nova/pairing.c ../components/nova/identity.c ../components/nova/bundle.c ../components/nova/parse.c $(CJSON_DIR)/cJSON.c board_guard.c $(BOARD_LIB)
	$(CC) $(CFLAGS) $(BOARD_FLAGS) $(INCLUDES) -DNOVA_PAIR_STEP_MS=1400 -DNOVA_PAIR_TOTAL_MS=2000 -DNOVA_PAIR_TEST_HOOKS $(filter %.c,$^) $(BOARD_LIB) -Wl,-rpath,$(abspath $(BOARD_DIR)) -lm -o $@

test-board-config: $(BOARD_DIR)/renew_peer $(BOARD_TESTS) $(BOARD_DIR)/voice_peer $(BOARD_DIR)/link_peer $(BOARD_DIR)/session_peer $(BOARD_DIR)/pairing_peer $(BOARD_DIR)/pair_server build/bundle-cases.txt build/server-cert-cases.txt build/test_voice build/test_endpoint $(BOARD_DIR)/test_link
	@for bin in session pairing pair_tls voice; do if NOVA_TEST_PEER_DIR=$(BOARD_DIR)/missing cargo run --offline --quiet --manifest-path interop/Cargo.toml --bin $$bin >$(BOARD_DIR)/missing-peer.log 2>&1; then echo "$$bin ignored peer directory"; exit 1; elif ! grep -q 'No such file or directory' $(BOARD_DIR)/missing-peer.log; then echo "$$bin peer rejection had wrong cause"; exit 1; else echo "$$bin rejected missing peer directory"; fi; done
	@if printf '#include <wolfssl/options.h>\n' | $(CC) $(BOARD_FLAGS) -I$(WOLFSSL_BUILD) -x c -fsyntax-only - >$(BOARD_DIR)/wrong-options.log 2>&1; then echo 'wrong options accepted'; exit 1; elif ! grep -q 'attempt to use poisoned "WOLFSSL_OPTIONS_H"' $(BOARD_DIR)/wrong-options.log; then echo 'options rejection had wrong cause'; exit 1; else echo 'host options header rejected'; fi
	@if printf 'int main(void) { return 0; }\n' | $(CC) -x c - -x none board_guard.c -L$(WOLFSSL_BUILD) -lwolfssl -o $(BOARD_DIR)/wrong-library >$(BOARD_DIR)/wrong-library.log 2>&1; then echo 'wrong library accepted'; exit 1; elif ! grep -q 'undefined reference to.*nova_board_wolfssl_marker' $(BOARD_DIR)/wrong-library.log; then echo 'library rejection had wrong cause'; exit 1; else echo 'host wolfSSL library rejected'; fi
	UBSAN_OPTIONS=halt_on_error=1 ./build/test_voice
	UBSAN_OPTIONS=halt_on_error=1 ./build/test_endpoint
	UBSAN_OPTIONS=halt_on_error=1 ./$(BOARD_DIR)/test_link
	UBSAN_OPTIONS=halt_on_error=1 ./$(BOARD_DIR)/test_bundle
	UBSAN_OPTIONS=halt_on_error=1 ./$(BOARD_DIR)/test_renewal_reply
	UBSAN_OPTIONS=halt_on_error=1 ./$(BOARD_DIR)/test_renewer
	UBSAN_OPTIONS=halt_on_error=1 ./$(BOARD_DIR)/test_server_cert
	UBSAN_OPTIONS=halt_on_error=1 ./$(BOARD_DIR)/test_identity
	UBSAN_OPTIONS=halt_on_error=1 ./$(BOARD_DIR)/test_pair_tls
	UBSAN_OPTIONS=halt_on_error=1 ./$(BOARD_DIR)/test_session_tls
	NOVA_TEST_PEER_DIR=$(BOARD_DIR) UBSAN_OPTIONS=halt_on_error=1 cargo run --offline --quiet --manifest-path interop/Cargo.toml --bin session
	NOVA_TEST_PEER_DIR=$(BOARD_DIR) UBSAN_OPTIONS=halt_on_error=1 cargo run --offline --quiet --manifest-path interop/Cargo.toml --bin pairing
	NOVA_TEST_PEER_DIR=$(BOARD_DIR) UBSAN_OPTIONS=halt_on_error=1 cargo run --offline --quiet --manifest-path interop/Cargo.toml --bin pair_tls
	NOVA_TEST_PEER_DIR=$(BOARD_DIR) UBSAN_OPTIONS=halt_on_error=1 cargo run --offline --quiet --manifest-path interop/Cargo.toml --bin renewal
	NOVA_TEST_PEER_DIR=$(BOARD_DIR) UBSAN_OPTIONS=halt_on_error=1 cargo run --offline --quiet --manifest-path interop/Cargo.toml --bin link
	NOVA_TEST_PEER_DIR=$(BOARD_DIR) UBSAN_OPTIONS=halt_on_error=1 cargo run --offline --quiet --manifest-path interop/Cargo.toml --bin voice

WAKE_FRONTEND = ../components/wake/frontend
WAKE_LIB = tensorflow/lite/experimental/microfrontend/lib
WAKE_NAMES = kiss_fft_int16 fft fft_util filterbank filterbank_util frontend frontend_util \
	log_lut log_scale log_scale_util noise_reduction noise_reduction_util \
	pcan_gain_control pcan_gain_control_util window window_util
WAKE_OBJECTS = $(addprefix build/wake/,$(addsuffix .o,$(WAKE_NAMES))) \
	build/wake/kiss_fft.o build/wake/kiss_fftr.o
WAKE_INCLUDES = -I../components/wake/include -I$(WAKE_FRONTEND) -I$(WAKE_FRONTEND)/kissfft

build/wake/%.o: $(WAKE_FRONTEND)/$(WAKE_LIB)/%.cc
	mkdir -p build/wake
	g++ -std=c++11 -g -fsanitize=address,undefined -fno-omit-frame-pointer -DFIXED_POINT=16 $(WAKE_INCLUDES) -c $< -o $@

build/wake/kiss_fft.o: $(WAKE_FRONTEND)/kissfft/kiss_fft.cc
	mkdir -p build/wake
	g++ -std=c++11 -g -fsanitize=address,undefined -fno-omit-frame-pointer -DFIXED_POINT=16 $(WAKE_INCLUDES) -c $< -o $@

build/wake/kiss_fftr.o: $(WAKE_FRONTEND)/kissfft/tools/kiss_fftr.cc
	mkdir -p build/wake
	g++ -std=c++11 -g -fsanitize=address,undefined -fno-omit-frame-pointer -DFIXED_POINT=16 $(WAKE_INCLUDES) -c $< -o $@

build/wake/features.o: ../components/wake/features.c ../components/wake/include/nova_wake_features.h
	mkdir -p build/wake
	$(CC) $(CFLAGS) $(WAKE_INCLUDES) -c $< -o $@

build/wake/test_features.o: test_wake_features.c wake_features_fixture.h ../components/wake/include/nova_wake_features.h
	mkdir -p build/wake
	$(CC) $(CFLAGS) $(WAKE_INCLUDES) -c $< -o $@

build/test_wake_features: build/wake/test_features.o build/wake/features.o $(WAKE_OBJECTS)
	g++ -g -fsanitize=address,undefined -fno-omit-frame-pointer $^ -lm \
		-Wl,--wrap=malloc -Wl,--wrap=calloc -o $@

build/test_wake_decide: test_wake_decide.c wake_decide_fixture.h ../components/wake/decide.c \
		../components/wake/include/nova_wake.h
	mkdir -p build
	$(CC) $(CFLAGS) -I../components/wake/include $(filter %.c,$^) -lm -o $@

build/test_mic_level: test_mic_level.c ../components/board/mic_level.c ../components/board/mic_level.h
	mkdir -p build
	$(CC) $(CFLAGS) -I../components/board $(filter %.c,$^) -lm -o $@

build/test_comic_status: test_comic_status.c ../components/ui/comic_status.c ../components/ui/include/ui/comic_status.h
	mkdir -p build
	$(CC) $(CFLAGS) $(INCLUDES) -I$(WOLFSSL_BUILD) -I$(WOLFSSL_DIR) -I../components/ui/include $(filter %.c,$^) -o $@

build/test_date_text: test_date_text.c ../components/ui/date_text.c ../components/ui/include/ui/date_text.h
	mkdir -p build
	$(CC) $(CFLAGS) -I../components/ui/include $(filter %.c,$^) -o $@

build/test_prelisten: test_prelisten.c ../components/board/prelisten.c ../components/board/prelisten.h ../components/ui/audio_buf.c ../components/ui/include/ui/audio_buf.h
	mkdir -p build
	$(CC) $(CFLAGS) -I../components/board -I../components/ui/include $(filter %.c,$^) -o $@

build/test_turn_integration: test_turn_integration.c ../components/board/nova_service_turn.c ../components/board/nova_audio.c ../components/board/prelisten.c ../components/board/turn_report.c ../components/nova/endpoint.c ../components/ui/voice_play.c ../components/wake/decide.c
	mkdir -p build
	$(CC) $(CFLAGS) -Istubs -I../components/board -I../components/wake/include -I../components/power_policy/include -I../components/ui/include $(INCLUDES) $^ -o $@

build/test_nova_audio: test_nova_audio.c ../components/board/nova_audio.c ../components/board/prelisten.c ../components/ui/voice_play.c
	mkdir -p build
	$(CC) $(CFLAGS) -Istubs -I../components/board -I../components/ui/include $(INCLUDES) $^ -o $@

build/test_speech_scroll: test_speech_scroll.c ../components/ui/speech_scroll.c ../components/ui/include/ui/speech_scroll.h
	mkdir -p build
	$(CC) $(CFLAGS) -I../components/ui/include $(filter %.c,$^) -o $@

build/test_speech_total: test_speech_total.c ../components/board/speech_total.c ../components/board/speech_total.h
	mkdir -p build
	$(CC) $(CFLAGS) -I../components/board $(filter %.c,$^) -o $@

build/test_quiet_sync: test_quiet_sync.c ../components/board/nova_quiet_sync.c
	mkdir -p build
	$(CC) $(CFLAGS) -I../components/board $^ -o $@

build/test_service_wants: test_service_wants.c ../components/board/nova_service_wants.c
	mkdir -p build
	$(CC) $(CFLAGS) -I../components/board $^ -o $@

build/test_zone: test_zone.c ../components/nova/zone.c ../components/nova/quiet.c ../components/nova/parse.c $(CJSON_DIR)/cJSON.c ../components/nova/include/nova/zone.h
	mkdir -p build
	$(CC) $(CFLAGS) $(INCLUDES) $(filter %.c,$^) -lm -o $@

build/test_quiet: test_quiet.c ../components/nova/quiet.c ../components/nova/parse.c $(CJSON_DIR)/cJSON.c ../components/nova/include/nova/quiet.h
	mkdir -p build
	$(CC) $(CFLAGS) $(INCLUDES) $(filter %.c,$^) -lm -o $@

build/test_power_policy: test_power_policy.c ../components/power_policy/power_policy.c ../components/power_policy/include/power_policy.h
	mkdir -p build
	$(CC) $(CFLAGS) -I../components/power_policy/include $(filter %.c,$^) -o $@

build/test_power_runtime: test_power_runtime.c ../components/power_policy/power_policy.c ../components/power_policy/power_runtime.c ../components/power_policy/include/power_runtime.h ../components/power_policy/include/power_policy.h
	mkdir -p build
	$(CC) $(CFLAGS) -I../components/power_policy/include $(filter %.c,$^) -o $@

build/test_power_disabled: test_power_disabled.c ../components/power_policy/power_board.c ../components/power_policy/include/power_board.h power_stubs/sdkconfig.h
	mkdir -p build
	$(CC) $(CFLAGS) -Ipower_stubs -I../components/power_policy/include $(filter %.c,$^) -o $@

build/test_service_turn: test_service_turn.c ../components/board/nova_service_turn.c ../components/power_policy/power_runtime.c ../components/power_policy/power_policy.c
	mkdir -p build
	$(CC) $(CFLAGS) -Istubs -I../components/board -I../components/nova/include -I../components/wake/include -I../components/power_policy/include $(filter %.c,$^) -o $@

build/test_power_board: test_power_board.c ../components/power_policy/power_board.c ../components/power_policy/power_runtime.c ../components/power_policy/power_policy.c
	mkdir -p build
	$(CC) $(CFLAGS) -Ipower_enabled_stubs -I../components/power_policy/include $(filter %.c,$^) -o $@

build/test_service_power: test_service_power.c ../components/board/nova_service_power.c
	mkdir -p build
	$(CC) $(CFLAGS) -I../components/board -I../components/nova/include -I../components/power_policy/include $(filter %.c,$^) -o $@

build/test_turn_report: test_turn_report.c ../components/board/turn_report.c
	mkdir -p build
	$(CC) $(CFLAGS) -I../components/board -I../components/nova/include $(filter %.c,$^) -o $@

build/test_store: test_store.c ../components/board/store.c ../components/ui/net_policy.c ../components/ui/wifi_networks.c ../components/ui/wifi_portable.c ../components/nova/zone.c ../components/nova/quiet.c ../components/nova/parse.c $(CJSON_DIR)/cJSON.c
	mkdir -p build
	$(CC) $(CFLAGS) -O2 -Istubs -I../components/board -I../components/ui/include $(INCLUDES) $^ -lm -o $@

build/test_unlink: test_unlink.c ../components/board/unlink.c ../components/board/identity_store.c ../components/ui/record.c
	mkdir -p build
	$(CC) $(CFLAGS) -DHOST_HEAP_TEST -Istubs -I../components/board -I../components/ui/include $^ -o $@

test: build/test_zone build/test_unlink build/test_store build/test_turn_integration build/test_turn_report build/test_service_power build/test_power_board build/test_service_turn build/test_power_disabled build/test_power_runtime build/test_power_policy build/test_trust_cache build/test_trust_store build/test_identity_trust build/test_trust_offer build/trust-cases.txt build/test_nova_audio build/test_quiet_sync build/test_service_wants build/test_quiet build/test_speech_total build/test_speech_scroll build/test_prelisten build/test_wake_features build/test_wake_decide build/test_mic_level build/test_comic_status build/test_date_text build/test_renewer build/test_renewal_reply build/test_renewal build/test_voice build/test_endpoint build/test_link build/test_session_tls build/test build/test_parse build/test_identity build/test_bundle build/test_pairing build/test_pair_tls build/test_ws build/test_server_cert build/bundle-cases.txt build/server-cert-cases.txt
	./build/test_unlink
	./build/test_store
	./build/test_turn_integration
	./build/test_turn_report
	./build/test_service_power
	./build/test_power_board
	./build/test_service_turn
	./build/test_power_disabled
	./build/test_power_runtime
	./build/test_power_policy
	./build/test_trust_cache
	./build/test_trust_store
	./build/test_identity_trust
	./build/test_trust_offer
	./build/test_nova_audio
	./build/test_quiet_sync
	./build/test_service_wants
	./build/test_quiet
	./build/test_zone
	./build/test_speech_total
	./build/test_speech_scroll
	./build/test_prelisten
	./build/test_wake_features
	./build/test_wake_decide
	./build/test_mic_level
	./build/test_comic_status
	./build/test_date_text
	./build/test_renewer
	./build/test_renewal_reply
	./build/test_renewal
	./build/test_voice
	./build/test_endpoint
	./build/test_link
	./build/test_session_tls
	./build/test
	./build/test_parse
	./build/test_identity
	./build/test_bundle
	./build/test_pairing
	./build/test_pair_tls
	./build/test_ws
	./build/test_server_cert

interop/target/debug/renewer_fixture: interop/src/bin/renewer_fixture.rs interop/Cargo.lock
	cargo build --offline --quiet --manifest-path interop/Cargo.toml --bin renewer_fixture

build/test_renewer: ../components/nova/include/nova/renewer.h test_renewer.c ../components/nova/renewer.c ../components/nova/renewal.c ../components/nova/renewal_reply.c ../components/nova/identity.c ../components/nova/proto.c ../components/nova/bundle.c ../components/nova/parse.c $(CJSON_DIR)/cJSON.c interop/target/debug/renewer_fixture
	mkdir -p build
	$(CC) $(CFLAGS) $(INCLUDES) -I$(WOLFSSL_BUILD) -I$(WOLFSSL_DIR) $(filter %.c,$^) \
		-L$(WOLFSSL_BUILD) -Wl,-rpath,$(abspath $(WOLFSSL_BUILD)) -lwolfssl -lm -o $@

build/test_renewal_reply: test_renewal_reply.c ../components/nova/renewal_reply.c ../components/nova/pairing.c ../components/nova/identity.c ../components/nova/proto.c ../components/nova/bundle.c ../components/nova/parse.c $(CJSON_DIR)/cJSON.c build/bundle-cases.txt
	mkdir -p build
	$(CC) $(CFLAGS) $(INCLUDES) -I$(WOLFSSL_BUILD) -I$(WOLFSSL_DIR) $(filter %.c,$^) \
		-L$(WOLFSSL_BUILD) -Wl,-rpath,$(abspath $(WOLFSSL_BUILD)) -lwolfssl -lm -o $@

build/test_renewal: test_renewal.c ../components/nova/renewal.c ../components/nova/include/nova/renewal.h
	mkdir -p build
	$(CC) $(CFLAGS) $(INCLUDES) $(filter %.c,$^) -o $@

build/test_endpoint: test_endpoint.c ../components/nova/endpoint.c ../components/nova/include/nova/endpoint.h
	mkdir -p build
	$(CC) $(CFLAGS) $(INCLUDES) $(filter %.c,$^) -o $@

build/test_voice: test_voice.c ../components/nova/voice.c ../components/nova/proto.c ../components/nova/frame.c ../components/nova/parse.c $(CJSON_DIR)/cJSON.c ../components/nova/include/nova/voice.h
	mkdir -p build
	$(CC) $(CFLAGS) $(INCLUDES) $(filter %.c,$^) -lm -o $@

build/test_link: test_link.c ../components/nova/link.c ../components/nova/proto.c ../components/nova/parse.c $(CJSON_DIR)/cJSON.c Makefile
	mkdir -p build
	$(CC) $(CFLAGS) $(INCLUDES) -I$(WOLFSSL_BUILD) -I$(WOLFSSL_DIR) -DNOVA_LINK_TEST_ALLOC $(filter %.c,$^) -Wl,--wrap=calloc -lm -o $@

build/test_session_tls: test_session_tls.c ../components/nova/session_tls.c ../components/nova/ws.c ../components/nova/identity.c ../components/nova/tls_profile.c ../components/nova/server_cert.c ../components/nova/bundle.c ../components/nova/parse.c $(CJSON_DIR)/cJSON.c
	mkdir -p build
	$(CC) $(CFLAGS) $(INCLUDES) -I$(WOLFSSL_BUILD) -I$(WOLFSSL_DIR) $^ \
		-L$(WOLFSSL_BUILD) -Wl,-rpath,$(abspath $(WOLFSSL_BUILD)) -lwolfssl -lm -o $@

build/trust-cases.txt: interop/src/bin/trust_fixture.rs interop/Cargo.lock
	mkdir -p build
	cargo run --offline --locked --quiet --manifest-path interop/Cargo.toml --bin trust_fixture > $@

build/test_trust_cache: test_trust_cache.c ../components/board/trust_cache.c
	mkdir -p build
	$(CC) $(CFLAGS) -I../components/board -I../components/nova/include $^ -o $@

build/test_identity_trust: test_identity_trust.c ../components/board/identity_store.c ../components/board/trust_cache.c ../components/ui/record.c ../components/nova/trust_store.c ../components/nova/trust_offer.c ../components/nova/bundle.c ../components/nova/parse.c $(CJSON_DIR)/cJSON.c build/trust-cases.txt
	mkdir -p build
	$(CC) $(CFLAGS) $(INCLUDES) -DHOST_HEAP_TEST -Istubs -I../components/board -I../components/ui/include -I$(WOLFSSL_BUILD) -I$(WOLFSSL_DIR) $(filter %.c,$^) \
		-L$(WOLFSSL_BUILD) -Wl,-rpath,$(abspath $(WOLFSSL_BUILD)) -lwolfssl -lm -o $@

build/test_trust_store: test_trust_store.c ../components/board/trust_service.c ../components/ui/bound_record.c ../components/nova/trust_store.c ../components/nova/trust_message.c ../components/nova/trust_offer.c ../components/nova/proto.c ../components/nova/bundle.c ../components/nova/parse.c $(CJSON_DIR)/cJSON.c build/trust-cases.txt
	mkdir -p build
	$(CC) $(CFLAGS) $(INCLUDES) -Istubs -I../components/board -I../components/ui/include -I$(WOLFSSL_BUILD) -I$(WOLFSSL_DIR) $(filter %.c,$^) \
		-L$(WOLFSSL_BUILD) -Wl,--wrap=wc_MlDsaKey_Init \
		-Wl,-rpath,$(abspath $(WOLFSSL_BUILD)) -lwolfssl -lm -o $@

build/test_trust_offer: test_trust_offer.c ../components/nova/trust_offer.c ../components/nova/trust_store.c ../components/nova/bundle.c ../components/nova/parse.c $(CJSON_DIR)/cJSON.c
	mkdir -p build
	$(CC) $(CFLAGS) $(INCLUDES) -I$(WOLFSSL_BUILD) -I$(WOLFSSL_DIR) $^ \
		-L$(WOLFSSL_BUILD) -Wl,--wrap=wc_MlDsaKey_Init \
		-Wl,-rpath,$(abspath $(WOLFSSL_BUILD)) -lwolfssl -lm -o $@

build/test_server_cert: test_server_cert.c ../components/nova/server_cert.c ../components/nova/bundle.c ../components/nova/parse.c $(CJSON_DIR)/cJSON.c
	mkdir -p build
	$(CC) $(CFLAGS) $(INCLUDES) -I$(WOLFSSL_BUILD) -I$(WOLFSSL_DIR) $^ \
		-L$(WOLFSSL_BUILD) -Wl,-rpath,$(abspath $(WOLFSSL_BUILD)) -lwolfssl -lm -o $@

build/server-cert-cases.txt: interop/src/bin/server_cert.rs interop/Cargo.lock
	mkdir -p build
	cargo run --offline --quiet --manifest-path interop/Cargo.toml --bin server_cert > $@

build/test_ws: test_ws.c ../components/nova/ws.c
	mkdir -p build
	$(CC) $(CFLAGS) $(INCLUDES) -I$(WOLFSSL_BUILD) -I$(WOLFSSL_DIR) $^ \
		-L$(WOLFSSL_BUILD) -Wl,-rpath,$(abspath $(WOLFSSL_BUILD)) -lwolfssl -o $@

build/test_pair_tls: test_pair_tls.c ../components/nova/pair_tls.c ../components/nova/tls_profile.c ../components/nova/pairing.c ../components/nova/identity.c ../components/nova/bundle.c ../components/nova/parse.c $(CJSON_DIR)/cJSON.c
	mkdir -p build
	$(CC) $(CFLAGS) $(INCLUDES) -I$(WOLFSSL_BUILD) -I$(WOLFSSL_DIR) $^ \
		-L$(WOLFSSL_BUILD) -Wl,-rpath,$(abspath $(WOLFSSL_BUILD)) -lwolfssl -lm -o $@

build/test_pairing: test_pairing.c ../components/nova/pairing.c ../components/nova/identity.c ../components/nova/bundle.c ../components/nova/parse.c $(CJSON_DIR)/cJSON.c
	mkdir -p build
	$(CC) $(CFLAGS) $(INCLUDES) -I$(WOLFSSL_BUILD) -I$(WOLFSSL_DIR) $^ \
		-L$(WOLFSSL_BUILD) -Wl,-rpath,$(abspath $(WOLFSSL_BUILD)) -lwolfssl -lm -o $@

build/test_bundle: test_bundle.c ../components/nova/bundle.c ../components/nova/parse.c $(CJSON_DIR)/cJSON.c
	mkdir -p build
	$(CC) $(CFLAGS) $(INCLUDES) -I$(WOLFSSL_BUILD) -I$(WOLFSSL_DIR) $^ \
		-L$(WOLFSSL_BUILD) -Wl,-rpath,$(abspath $(WOLFSSL_BUILD)) -lwolfssl -lm -o $@

build/bundle-cases.txt: build/identity_msgs interop/src/bin/bundle.rs interop/Cargo.lock
	set -o pipefail; ./build/identity_msgs | cargo run --offline --quiet --manifest-path interop/Cargo.toml --bin bundle -- make > $@

build/test_identity: test_identity.c ../components/nova/identity.c
	mkdir -p build
	$(CC) $(CFLAGS) $(INCLUDES) -I$(WOLFSSL_BUILD) -I$(WOLFSSL_DIR) $^ \
		-L$(WOLFSSL_BUILD) -Wl,-rpath,$(abspath $(WOLFSSL_BUILD)) -lwolfssl -o $@

build/test_parse: test_parse.c ../components/nova/parse.c $(CJSON_DIR)/cJSON.c
	mkdir -p build
	$(CC) $(CFLAGS) $(INCLUDES) $^ -lm -o $@

build/test: test.c ../components/nova/frame.c ../components/nova/reader.c ../components/nova/proto.c
	mkdir -p build
	$(CC) $(CFLAGS) $(INCLUDES) $^ -o $@

build/identity_msgs: identity_msgs.c ../components/nova/identity.c
	mkdir -p build
	$(CC) $(CFLAGS) $(INCLUDES) -I$(WOLFSSL_BUILD) -I$(WOLFSSL_DIR) $^ \
		-L$(WOLFSSL_BUILD) -Wl,-rpath,$(abspath $(WOLFSSL_BUILD)) -lwolfssl -o $@

build/build_msgs: build_msgs.c ../components/nova/proto.c
	mkdir -p build
	$(CC) $(CFLAGS) $(INCLUDES) $^ -o $@

build/parse_msgs: parse_msgs.c ../components/nova/parse.c $(CJSON_DIR)/cJSON.c
	mkdir -p build
	$(CC) $(CFLAGS) $(INCLUDES) $^ -lm -o $@

build/bundle_check: bundle_check.c ../components/nova/bundle.c ../components/nova/parse.c $(CJSON_DIR)/cJSON.c
	mkdir -p build
	$(CC) $(CFLAGS) $(INCLUDES) -I$(WOLFSSL_BUILD) -I$(WOLFSSL_DIR) $^ \
		-L$(WOLFSSL_BUILD) -Wl,-rpath,$(abspath $(WOLFSSL_BUILD)) -lwolfssl -lm -o $@

build/pairing_peer: pairing_peer.c ../components/nova/pairing.c ../components/nova/identity.c ../components/nova/bundle.c ../components/nova/parse.c $(CJSON_DIR)/cJSON.c
	mkdir -p build
	$(CC) $(CFLAGS) $(INCLUDES) -I$(WOLFSSL_BUILD) -I$(WOLFSSL_DIR) $^ \
		-L$(WOLFSSL_BUILD) -Wl,-rpath,$(abspath $(WOLFSSL_BUILD)) -lwolfssl -lm -o $@

build/pair_server: pair_server.c ../components/nova/pair_tls.c ../components/nova/tls_profile.c ../components/nova/pairing.c ../components/nova/identity.c ../components/nova/bundle.c ../components/nova/parse.c $(CJSON_DIR)/cJSON.c
	mkdir -p build
	$(CC) $(CFLAGS) $(INCLUDES) -DNOVA_PAIR_STEP_MS=1400 -DNOVA_PAIR_TOTAL_MS=2000 -DNOVA_PAIR_TEST_HOOKS \
		-I$(WOLFSSL_BUILD) -I$(WOLFSSL_DIR) $^ \
		-L$(WOLFSSL_BUILD) -Wl,-rpath,$(abspath $(WOLFSSL_BUILD)) -lwolfssl -lm -o $@

build/server_cert_check: server_cert_check.c ../components/nova/server_cert.c ../components/nova/bundle.c ../components/nova/parse.c $(CJSON_DIR)/cJSON.c
	mkdir -p build
	$(CC) $(CFLAGS) $(INCLUDES) -I$(WOLFSSL_BUILD) -I$(WOLFSSL_DIR) $^ \
		-L$(WOLFSSL_BUILD) -Wl,-rpath,$(abspath $(WOLFSSL_BUILD)) -lwolfssl -lm -o $@

build/session_peer: session_peer.c ../components/nova/session_tls.c ../components/nova/ws.c ../components/nova/identity.c ../components/nova/tls_profile.c ../components/nova/server_cert.c ../components/nova/bundle.c ../components/nova/parse.c ../components/nova/proto.c $(CJSON_DIR)/cJSON.c
	mkdir -p build
	$(CC) $(CFLAGS) $(INCLUDES) -I$(WOLFSSL_BUILD) -I$(WOLFSSL_DIR) $^ \
		-L$(WOLFSSL_BUILD) -Wl,-rpath,$(abspath $(WOLFSSL_BUILD)) -lwolfssl -lm -o $@

build/link_peer: link_peer.c ../components/nova/link.c ../components/nova/session_tls.c ../components/nova/ws.c ../components/nova/identity.c ../components/nova/tls_profile.c ../components/nova/server_cert.c ../components/nova/bundle.c ../components/nova/parse.c ../components/nova/proto.c $(CJSON_DIR)/cJSON.c
	mkdir -p build
	$(CC) $(CFLAGS) $(INCLUDES) -I$(WOLFSSL_BUILD) -I$(WOLFSSL_DIR) $^ \

build/renew_peer: renew_peer.c ../components/nova/link.c ../components/nova/session_tls.c ../components/nova/ws.c ../components/nova/identity.c ../components/nova/tls_profile.c ../components/nova/server_cert.c ../components/nova/bundle.c ../components/nova/parse.c ../components/nova/proto.c ../components/nova/renewer.c ../components/nova/renewal.c ../components/nova/renewal_reply.c $(CJSON_DIR)/cJSON.c
	mkdir -p build
	$(CC) $(CFLAGS) $(INCLUDES) -I$(WOLFSSL_BUILD) -I$(WOLFSSL_DIR) $^ \
		-L$(WOLFSSL_BUILD) -Wl,-rpath,$(abspath $(WOLFSSL_BUILD)) -lwolfssl -lm -o $@

build/voice_peer: voice_peer.c ../components/nova/voice.c ../components/nova/endpoint.c ../components/nova/frame.c ../components/nova/link.c ../components/nova/session_tls.c ../components/nova/ws.c ../components/nova/identity.c ../components/nova/tls_profile.c ../components/nova/server_cert.c ../components/nova/bundle.c ../components/nova/parse.c ../components/nova/proto.c $(CJSON_DIR)/cJSON.c
	mkdir -p build
	$(CC) $(CFLAGS) $(INCLUDES) -I$(WOLFSSL_BUILD) -I$(WOLFSSL_DIR) $^ \
		-L$(WOLFSSL_BUILD) -Wl,-rpath,$(abspath $(WOLFSSL_BUILD)) -lwolfssl -lm -o $@

interop: build/renew_peer build/voice_peer build/link_peer build/session_peer build/build_msgs build/parse_msgs build/identity_msgs build/bundle_check build/pairing_peer build/pair_server build/server_cert_check
	cargo run --offline --quiet --manifest-path interop/Cargo.toml --bin renewal
	set -o pipefail; ./build/build_msgs | cargo run --offline --quiet --manifest-path interop/Cargo.toml --bin nova-esp-interop | diff -u interop/expected.txt -
	set -o pipefail; cargo run --offline --quiet --manifest-path interop/Cargo.toml --bin emit | ./build/parse_msgs | diff -u interop/expected_parse.txt -
	set -o pipefail; ./build/identity_msgs | cargo run --offline --quiet --manifest-path interop/Cargo.toml --bin identity
	set -o pipefail; ./build/identity_msgs | cargo run --offline --quiet --manifest-path interop/Cargo.toml --bin bundle -- make | tee build/bundle-cases.txt | ./build/bundle_check
	cargo run --offline --quiet --manifest-path interop/Cargo.toml --bin pairing
	cargo run --offline --quiet --manifest-path interop/Cargo.toml --bin pair_tls
	set -o pipefail; cargo run --offline --quiet --manifest-path interop/Cargo.toml --bin server_cert | tee build/server-cert-cases.txt | ./build/server_cert_check
	cargo run --offline --quiet --manifest-path interop/Cargo.toml --bin session
	cargo run --offline --quiet --manifest-path interop/Cargo.toml --bin link
	cargo run --offline --quiet --manifest-path interop/Cargo.toml --bin voice
