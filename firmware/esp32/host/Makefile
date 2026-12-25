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

test: build/test build/test_parse build/test_identity
	./build/test
	./build/test_parse
	./build/test_identity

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

interop: build/build_msgs build/parse_msgs build/identity_msgs
	set -o pipefail; ./build/build_msgs | cargo run --offline --quiet --manifest-path interop/Cargo.toml --bin nova-esp-interop | diff -u interop/expected.txt -
	set -o pipefail; cargo run --offline --quiet --manifest-path interop/Cargo.toml --bin emit | ./build/parse_msgs | diff -u interop/expected_parse.txt -
	set -o pipefail; ./build/identity_msgs | cargo run --offline --quiet --manifest-path interop/Cargo.toml --bin identity
