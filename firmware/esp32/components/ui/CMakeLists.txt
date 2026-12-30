idf_component_register(SRCS "volume_mute.c" "address_policy.c" "qr_view.c" "qrcodegen.c" "screen_power.c" "boot_button.c" "speech_scroll.c" "voice_play.c" "voice_status.c" "audio_io_policy.c" "audio_buf.c" "voice_view.c" "draw.c" "comic_draw.c" "comic_view.c" "settings_view.c" "links_view.c" "name_text.c" "net_policy.c" "wifi_networks.c" "record.c" "bound_record.c" "pair_policy.c" "screen_policy.c" "pair_view.c" "lan.c" "font.c" "font_data.c" "wifi_setup.c" "wifi_view.c" "wifi_portable.c" "idle_view.c" "assets/comic_fonts.c" "assets/comic_icons.c" "assets/comic_avatars.c" INCLUDE_DIRS "include" REQUIRES nova)
target_compile_options(${COMPONENT_LIB} PRIVATE -Werror -O2)
target_compile_definitions(${COMPONENT_LIB} PRIVATE
    COMIC_AVATAR_BIN="${CMAKE_CURRENT_LIST_DIR}/assets/comic_avatars.bin")
set_property(SOURCE assets/comic_avatars.c APPEND PROPERTY OBJECT_DEPENDS
    "${CMAKE_CURRENT_LIST_DIR}/assets/comic_avatars.bin")
