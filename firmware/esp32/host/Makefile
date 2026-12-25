SHELL = /bin/bash
CC = gcc
CFLAGS = -std=c11 -Wall -Wextra -Werror -g -fsanitize=address,undefined -fno-omit-frame-pointer
CJSON_DIR ?= ../../../target/esp-spike/esp-idf/components/json/cJSON
WOLFSSL_DIR ?= ../../../target/esp-spike/wolfssl
WOLFSSL_BUILD ?= ../../../target/esp-spike/build
INCLUDES = -I../components/nova/include -I$(CJSON_DIR)
export PATH := $(HOME)/.cargo/bin:$(PATH)
export CARGO_BUILD_JOBS = 2

.PHONY: test interop

test: build/test_session_tls build/test build/test_parse build/test_identity build/test_bundle build/test_pairing build/test_pair_tls build/test_ws build/test_server_cert build/bundle-cases.txt build/server-cert-cases.txt
	./build/test_session_tls
	./build/test
	./build/test_parse
	./build/test_identity
	./build/test_bundle
	./build/test_pairing
	./build/test_pair_tls
	./build/test_ws
	./build/test_server_cert

build/test_session_tls: test_session_tls.c ../components/nova/session_tls.c ../components/nova/ws.c ../components/nova/identity.c ../components/nova/tls_profile.c ../components/nova/server_cert.c ../components/nova/bundle.c ../components/nova/parse.c $(CJSON_DIR)/cJSON.c
	mkdir -p build
	$(CC) $(CFLAGS) $(INCLUDES) -I$(WOLFSSL_BUILD) -I$(WOLFSSL_DIR) $^ \
		-L$(WOLFSSL_BUILD) -Wl,-rpath,$(abspath $(WOLFSSL_BUILD)) -lwolfssl -lm -o $@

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

interop: build/session_peer build/build_msgs build/parse_msgs build/identity_msgs build/bundle_check build/pairing_peer build/pair_server build/server_cert_check
	set -o pipefail; ./build/build_msgs | cargo run --offline --quiet --manifest-path interop/Cargo.toml --bin nova-esp-interop | diff -u interop/expected.txt -
	set -o pipefail; cargo run --offline --quiet --manifest-path interop/Cargo.toml --bin emit | ./build/parse_msgs | diff -u interop/expected_parse.txt -
	set -o pipefail; ./build/identity_msgs | cargo run --offline --quiet --manifest-path interop/Cargo.toml --bin identity
	set -o pipefail; ./build/identity_msgs | cargo run --offline --quiet --manifest-path interop/Cargo.toml --bin bundle -- make | tee build/bundle-cases.txt | ./build/bundle_check
	cargo run --offline --quiet --manifest-path interop/Cargo.toml --bin pairing
	cargo run --offline --quiet --manifest-path interop/Cargo.toml --bin pair_tls
	set -o pipefail; cargo run --offline --quiet --manifest-path interop/Cargo.toml --bin server_cert | tee build/server-cert-cases.txt | ./build/server_cert_check
	cargo run --offline --quiet --manifest-path interop/Cargo.toml --bin session
