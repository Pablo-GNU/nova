.DEFAULT_GOAL := test
CC = gcc
CFLAGS = -std=c11 -Wall -Wextra -Werror -fsanitize=address,undefined -fno-omit-frame-pointer -I../components/ui/include -I../components/nova/include
UI = ../components/ui/draw.c ../components/ui/font.c ../components/ui/font_data.c ../components/ui/name_text.c
HEADERS = ../components/ui/include/ui/draw.h ../components/ui/include/ui/font.h
COMIC_AVATAR_BIN = $(abspath ../components/ui/assets/comic_avatars.bin)
COMIC_CFLAGS = -DCOMIC_AVATAR_BIN='"$(COMIC_AVATAR_BIN)"'

.PHONY: test shots bench

COMIC = ../components/ui/comic_draw.c ../components/ui/comic_view.c ../components/ui/assets/comic_fonts.c ../components/ui/assets/comic_icons.c ../components/ui/assets/comic_avatars.c

build/bench_comic: bench_comic.c $(COMIC) $(UI) $(COMIC_AVATAR_BIN)
	mkdir -p build
	$(CC) -std=c11 -O2 -Wall -Wextra -Werror -I../components/ui/include -I../components/nova/include $(COMIC_CFLAGS) $(filter %.c,$^) -o $@

bench: build/bench_comic
	./build/bench_comic

build/test_comic_ellipse: test_comic_ellipse.c $(COMIC) $(UI) $(COMIC_AVATAR_BIN)
	mkdir -p build
	$(CC) $(CFLAGS) $(COMIC_CFLAGS) $(filter-out ../components/ui/comic_draw.c,$(filter %.c,$^)) -o $@

build/test_comic_pixels: test_comic_pixels.c ../components/ui/settings_view.c ../components/ui/wifi_setup.c ../components/ui/wifi_view.c ../components/ui/pair_view.c $(COMIC) $(UI) $(COMIC_AVATAR_BIN)
	mkdir -p build
	$(CC) $(CFLAGS) $(COMIC_CFLAGS) $(filter %.c,$^) -o $@

build/test_comic_view: test_comic_view.c $(COMIC) $(UI) $(COMIC_AVATAR_BIN)
	mkdir -p build
	$(CC) $(CFLAGS) $(COMIC_CFLAGS) test_comic_view.c $(COMIC) $(UI) -o $@

build/test_comic_draw: test_comic_draw.c $(COMIC) $(UI) $(COMIC_AVATAR_BIN)
	mkdir -p build
	$(CC) $(CFLAGS) $(COMIC_CFLAGS) test_comic_draw.c $(COMIC) $(UI) -o $@

WIFI = ../components/ui/wifi_setup.c ../components/ui/wifi_view.c ../components/ui/comic_draw.c ../components/ui/assets/comic_fonts.c ../components/ui/assets/comic_icons.c ../components/ui/assets/comic_avatars.c
WIFI_HEADERS = ../components/ui/include/ui/wifi_setup.h ../components/ui/include/ui/wifi_view.h

build/test_settings_view: test_settings_view.c ../components/ui/settings_view.c $(COMIC) $(UI) $(COMIC_AVATAR_BIN)
	mkdir -p build
	$(CC) $(CFLAGS) $(COMIC_CFLAGS) test_settings_view.c ../components/ui/settings_view.c $(COMIC) $(UI) -o $@

build/test_links_view: test_links_view.c ../components/ui/links_view.c ../components/ui/include/ui/links_view.h ../components/ui/qr_view.c ../components/ui/qrcodegen.c $(COMIC) $(UI) $(COMIC_AVATAR_BIN)
	mkdir -p build
	$(CC) $(CFLAGS) $(COMIC_CFLAGS) -Wl,--wrap=qr_view_wipe -Wl,--wrap=comic_text -Wl,--wrap=comic_text_center -Wl,--wrap=comic_text_box $(filter %.c,$^) -o $@

build/test_qr_view: test_qr_view.c ../components/ui/qr_view.c ../components/ui/qrcodegen.c $(UI)
	mkdir -p build
	$(CC) $(CFLAGS) $^ -o $@

build/qr_shots: qr_shots.c ../components/ui/qr_view.c ../components/ui/qrcodegen.c $(UI)
	mkdir -p build
	$(CC) $(CFLAGS) $^ -o $@

build/test_address_policy: test_address_policy.c ../components/ui/address_policy.c
	mkdir -p build
	$(CC) $(CFLAGS) $^ -o $@

build/test_volume_mute: test_volume_mute.c ../components/ui/volume_mute.c
	mkdir -p build
	$(CC) $(CFLAGS) $^ -o $@

test: build/test_volume_mute build/test_address_policy build/qr_shots build/test_qr_view build/test_links_view build/test_wifi_networks build/test_screen_power build/test_comic_ellipse build/test_comic_pixels build/test_settings_view build/test_comic_view build/test_comic_draw build/test_boot_button build/test_voice_status build/test_voice_play build/test_audio_io_policy build/test_voice_view build/test_audio_buf build/test_screen_policy build/test_bound_record build/test_pair_policy build/test_lan build/test_pair_view build/test_record build/test_policy build/test_portable build/test_draw build/test_text build/test_wifi build/test_wifi_regress build/test_view
	./build/test_volume_mute
	./build/test_address_policy
	./build/test_links_view
	./build/test_qr_view
	./build/qr_shots
	./build/test_screen_power
	./build/test_comic_ellipse
	./build/test_comic_view
	./build/test_comic_pixels
	./build/test_settings_view
	python3 -I test_no_mock_text.py
	./build/test_comic_draw
	./build/test_boot_button
	./build/test_voice_view
	./build/test_voice_status
	./build/test_voice_play
	./build/test_audio_io_policy
	./build/test_audio_buf
	./build/test_screen_policy
	./build/test_pair_policy
	./build/test_bound_record
	./build/test_lan
	./build/test_pair_view
	./build/test_record
	./build/test_policy
	./build/test_wifi_networks
	./build/test_portable
	./build/test_draw
	./build/test_text
	./build/test_wifi
	./build/test_wifi_regress
	./build/test_view

build/test_screen_power: test_screen_power.c ../components/ui/screen_power.c
	mkdir -p build
	$(CC) $(CFLAGS) $^ -o $@

build/test_boot_button: test_boot_button.c ../components/ui/boot_button.c
	mkdir -p build
	$(CC) $(CFLAGS) $^ -o $@

build/test_voice_status: test_voice_status.c $(UI) ../components/ui/voice_view.c ../components/ui/voice_status.c
	mkdir -p build
	$(CC) $(CFLAGS) -I../../../target/esp-spike/build -I../../../target/esp-spike/wolfssl $^ -o $@

build/test_voice_play: test_voice_play.c ../components/ui/voice_play.c
	mkdir -p build
	$(CC) $(CFLAGS) $^ -o $@

build/test_voice_view: test_voice_view.c $(UI) ../components/ui/voice_view.c
	mkdir -p build
	$(CC) $(CFLAGS) $^ -o $@

build/test_audio_io_policy: test_audio_io_policy.c ../components/ui/audio_io_policy.c
	mkdir -p build
	$(CC) $(CFLAGS) $^ -o $@

build/test_audio_buf: test_audio_buf.c ../components/ui/audio_buf.c
	mkdir -p build
	$(CC) $(CFLAGS) -pthread $^ -o $@

build/test_screen_policy: test_screen_policy.c ../components/ui/screen_policy.c
	mkdir -p build
	$(CC) $(CFLAGS) $^ -o $@

build/test_bound_record: test_bound_record.c ../components/ui/bound_record.c
	mkdir -p build
	$(CC) $(CFLAGS) $^ -o $@

build/test_pair_policy: test_pair_policy.c ../components/ui/pair_policy.c
	mkdir -p build
	$(CC) $(CFLAGS) $^ -o $@

build/test_lan: test_lan.c ../components/ui/lan.c
	mkdir -p build
	$(CC) $(CFLAGS) $^ -o $@

build/test_pair_view: test_pair_view.c $(UI) ../components/ui/pair_view.c $(COMIC) $(COMIC_AVATAR_BIN)
	mkdir -p build
	$(CC) $(CFLAGS) $(COMIC_CFLAGS) $(filter %.c,$^) -o $@

build/test_record: test_record.c ../components/ui/record.c
	mkdir -p build
	$(CC) $(CFLAGS) $^ -o $@

build/test_wifi_networks: test_wifi_networks.c ../components/ui/wifi_networks.c ../components/ui/wifi_portable.c
	mkdir -p build
	$(CC) $(CFLAGS) $^ -o $@

build/test_policy: test_policy.c ../components/ui/net_policy.c ../components/ui/wifi_networks.c ../components/ui/wifi_portable.c
	mkdir -p build
	$(CC) $(CFLAGS) $^ -o $@

build/test_portable: test_portable.c $(UI) $(WIFI) ../components/ui/wifi_portable.c ../components/ui/idle_view.c
	mkdir -p build
	$(CC) $(CFLAGS) $(COMIC_CFLAGS) $^ -o $@

build/test_view: test_view.c $(UI) $(WIFI) $(HEADERS) $(WIFI_HEADERS)
	mkdir -p build
	$(CC) $(CFLAGS) $(COMIC_CFLAGS) test_view.c $(UI) $(WIFI) -o $@

build/test_wifi_regress: test_wifi_regress.c ../components/ui/wifi_setup.c ../components/ui/include/ui/wifi_setup.h
	mkdir -p build
	$(CC) $(CFLAGS) test_wifi_regress.c ../components/ui/wifi_setup.c -o $@

build/test_wifi: test_wifi.c $(UI) $(WIFI) $(HEADERS) $(WIFI_HEADERS)
	mkdir -p build
	$(CC) $(CFLAGS) $(COMIC_CFLAGS) test_wifi.c $(UI) $(WIFI) -o $@

build/test_text: test_text.c $(UI) $(HEADERS)
	mkdir -p build
	$(CC) $(CFLAGS) test_text.c $(UI) -o $@

build/test_draw: test_draw.c $(UI) $(HEADERS)
	mkdir -p build
	$(CC) $(CFLAGS) test_draw.c $(UI) -o $@

build/links_shots: links_shots.c ../components/ui/links_view.c ../components/ui/qr_view.c ../components/ui/qrcodegen.c $(COMIC) $(UI) $(COMIC_AVATAR_BIN)
	mkdir -p build
	$(CC) $(CFLAGS) $(COMIC_CFLAGS) $(filter %.c,$^) -o $@

.PHONY: links-shots
links-shots: build/links_shots
	python3 -I links_shots.py

build/settings_shots: settings_shots.c ../components/ui/settings_view.c $(COMIC) $(UI) $(COMIC_AVATAR_BIN)
	mkdir -p build
	$(CC) $(CFLAGS) $(COMIC_CFLAGS) settings_shots.c ../components/ui/settings_view.c $(COMIC) $(UI) -o $@

build/comic_shots: comic_shots.c ../components/ui/speech_scroll.c $(COMIC) $(UI) $(COMIC_AVATAR_BIN)
	mkdir -p build
	$(CC) $(CFLAGS) $(COMIC_CFLAGS) comic_shots.c ../components/ui/speech_scroll.c $(COMIC) $(UI) -o $@

build/shots: shots.c $(UI) $(HEADERS)
	mkdir -p build
	$(CC) $(CFLAGS) shots.c $(UI) -o $@

build/wifi_shots: wifi_shots.c $(UI) $(WIFI) $(HEADERS) $(WIFI_HEADERS)
	mkdir -p build
	$(CC) $(CFLAGS) $(COMIC_CFLAGS) wifi_shots.c $(UI) $(WIFI) -o $@

build/idle_shots: idle_shots.c $(UI) ../components/ui/idle_view.c $(COMIC) $(COMIC_AVATAR_BIN)
	mkdir -p build
	$(CC) $(CFLAGS) $(COMIC_CFLAGS) $(filter %.c,$^) -o $@

build/pair_shots: pair_shots.c $(UI) ../components/ui/pair_view.c $(COMIC) $(COMIC_AVATAR_BIN)
	mkdir -p build
	$(CC) $(CFLAGS) $(COMIC_CFLAGS) $(filter %.c,$^) -o $@

build/voice_shots: voice_shots.c $(UI) ../components/ui/voice_view.c
	mkdir -p build
	$(CC) $(CFLAGS) $^ -o $@

shots: build/settings_shots build/comic_shots build/shots build/wifi_shots build/idle_shots build/pair_shots build/voice_shots
	python3 -I png.py
	python3 -I wifi_keyboard_shots.py
	python3 -I wifi_comic_sheet.py
	python3 -I comic_shots.py
	python3 -I settings_shots.py
	python3 -I pair_idle_sheet.py
