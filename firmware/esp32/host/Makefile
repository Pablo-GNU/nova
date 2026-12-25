SHELL = /bin/bash
CC = gcc
CFLAGS = -std=c11 -Wall -Wextra -Werror -g -fsanitize=address,undefined -fno-omit-frame-pointer
INCLUDES = -I../components/nova/include
export PATH := $(HOME)/.cargo/bin:$(PATH)
export CARGO_BUILD_JOBS = 2

.PHONY: test interop

test: build/test
	./build/test

build/test: test.c ../components/nova/frame.c ../components/nova/reader.c ../components/nova/proto.c
	mkdir -p build
	$(CC) $(CFLAGS) $(INCLUDES) $^ -o $@

build/build_msgs: build_msgs.c ../components/nova/proto.c
	mkdir -p build
	$(CC) $(CFLAGS) $(INCLUDES) $^ -o $@

interop: build/build_msgs
	set -o pipefail; ./build/build_msgs | cargo run --offline --quiet --manifest-path interop/Cargo.toml | diff -u interop/expected.txt -
