CC = gcc
CFLAGS = -std=c11 -Wall -Wextra -Werror -fsanitize=address,undefined -fno-omit-frame-pointer -I../components/ui/include
UI = ../components/ui/draw.c ../components/ui/font.c ../components/ui/font_data.c
HEADERS = ../components/ui/include/ui/draw.h ../components/ui/include/ui/font.h

.PHONY: test shots

test: build/test_draw build/test_text
	./build/test_draw
	./build/test_text

build/test_text: test_text.c $(UI) $(HEADERS)
	mkdir -p build
	$(CC) $(CFLAGS) test_text.c $(UI) -o $@

build/test_draw: test_draw.c $(UI) $(HEADERS)
	mkdir -p build
	$(CC) $(CFLAGS) test_draw.c $(UI) -o $@

build/shots: shots.c $(UI) $(HEADERS)
	mkdir -p build
	$(CC) $(CFLAGS) shots.c $(UI) -o $@

shots: build/shots
	python3 -I png.py
