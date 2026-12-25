set(frontend_dir frontend/tensorflow/lite/experimental/microfrontend/lib)
set(frontend_sources
    frontend/kissfft/kiss_fft.cc
    frontend/kissfft/tools/kiss_fftr.cc
    ${frontend_dir}/kiss_fft_int16.cc
    ${frontend_dir}/fft.cc
    ${frontend_dir}/fft_util.cc
    ${frontend_dir}/filterbank.cc
    ${frontend_dir}/filterbank_util.cc
    ${frontend_dir}/frontend.cc
    ${frontend_dir}/frontend_util.cc
    ${frontend_dir}/log_lut.cc
    ${frontend_dir}/log_scale.cc
    ${frontend_dir}/log_scale_util.cc
    ${frontend_dir}/noise_reduction.cc
    ${frontend_dir}/noise_reduction_util.cc
    ${frontend_dir}/pcan_gain_control.cc
    ${frontend_dir}/pcan_gain_control_util.cc
    ${frontend_dir}/window.cc
    ${frontend_dir}/window_util.cc)
set(wake_sources decide.c features.c model.cc ${frontend_sources})
if(NOVA_WAKE_SELFTEST)
    list(APPEND wake_sources selftest.c selftest_audio.c)
endif()
idf_component_register(SRCS ${wake_sources}
    INCLUDE_DIRS include frontend frontend/kissfft
    REQUIRES esp-tflite-micro esp-nn esp_psram esp_timer
    EMBED_FILES model/wake.tflite)
target_compile_options(${COMPONENT_LIB} PRIVATE -Werror)
target_compile_definitions(${COMPONENT_LIB} PRIVATE FIXED_POINT=16)
set_source_files_properties(features.c model.cc ${frontend_sources} PROPERTIES COMPILE_OPTIONS -O2)
idf_component_get_property(tflm_lib esp-tflite-micro COMPONENT_LIB)
idf_component_get_property(nn_lib esp-nn COMPONENT_LIB)
target_link_libraries(${tflm_lib} PUBLIC ${nn_lib})
