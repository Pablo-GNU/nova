#include "nova_wake_features.h"

#include <string.h>
#include "tensorflow/lite/experimental/microfrontend/lib/frontend_util.h"

int nova_wake_features_init(nova_wake_features *state)
{
    struct FrontendConfig config;
    memset(&config, 0, sizeof(config));
    config.window.size_ms = 30;
    config.window.step_size_ms = 10;
    config.filterbank.num_channels = 40;
    config.filterbank.lower_band_limit = 125.0f;
    config.filterbank.upper_band_limit = 7500.0f;
    config.noise_reduction.smoothing_bits = 10;
    config.noise_reduction.even_smoothing = 0.025f;
    config.noise_reduction.odd_smoothing = 0.06f;
    config.noise_reduction.min_signal_remaining = 0.05f;
    config.pcan_gain_control.enable_pcan = 1;
    config.pcan_gain_control.strength = 0.95f;
    config.pcan_gain_control.offset = 80.0f;
    config.pcan_gain_control.gain_bits = 21;
    config.log_scale.enable_log = 1;
    config.log_scale.scale_shift = 6;
    if (!FrontendPopulateState(&config, &state->frontend, 16000)) {
        FrontendFreeStateContents(&state->frontend);
        memset(state, 0, sizeof(*state));
        return 0;
    }
    return 1;
}

void nova_wake_features_reset(nova_wake_features *state)
{
    FrontendReset(&state->frontend);
}

void nova_wake_features_free(nova_wake_features *state)
{
    FrontendFreeStateContents(&state->frontend);
    memset(state, 0, sizeof(*state));
}

int8_t nova_wake_features_quantize(uint16_t raw)
{
    float value = (float)raw * 0.0390625f / 0.10196078568696976f - 128.0f;
    if (value > 127.0f) {
        value = 127.0f;
    }
    return (int8_t)value;
}

void nova_wake_features_process(nova_wake_features *state, const int16_t *samples,
                                size_t count, nova_wake_features_callback callback, void *context)
{
    while (count > 0) {
        size_t consumed = 0;
        struct FrontendOutput output = FrontendProcessSamples(&state->frontend, samples, count,
                                                               &consumed);
        samples += consumed;
        count -= consumed;
        if (output.size) {
            int8_t values[40];
            for (size_t i = 0; i < 40; ++i) {
                values[i] = nova_wake_features_quantize(output.values[i]);
            }
            callback(context, values);
        }
    }
}
