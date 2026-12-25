idf_component_register(SRCS "voice_play.c" "audio_io_policy.c" "audio_buf.c" "voice_view.c" "draw.c" "name_text.c" "net_policy.c" "record.c" "bound_record.c" "pair_policy.c" "screen_policy.c" "pair_view.c" "lan.c" "font.c" "font_data.c" "wifi_setup.c" "wifi_view.c" "wifi_portable.c" "idle_view.c" INCLUDE_DIRS "include")
target_compile_options(${COMPONENT_LIB} PRIVATE -Werror)
