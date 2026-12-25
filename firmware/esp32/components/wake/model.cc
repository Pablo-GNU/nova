#include "nova_wake_model.h"

#include <cmath>
#include <cstring>
#include <new>

#include "esp_heap_caps.h"
#include "esp_log.h"
#include "tensorflow/lite/micro/micro_interpreter.h"
#include "tensorflow/lite/micro/micro_mutable_op_resolver.h"
#include "tensorflow/lite/micro/micro_resource_variable.h"

extern const unsigned char wake_data[] asm("_binary_wake_tflite_start");

static constexpr size_t arena_size = 96 * 1024;
static const char *const tag = "wake_model";

struct nova_wake_model {
    tflite::MicroMutableOpResolver<13> resolver;
    tflite::MicroResourceVariables *variables;
    tflite::MicroInterpreter *interpreter;
    alignas(16) unsigned char interpreter_storage[sizeof(tflite::MicroInterpreter)];
    alignas(16) unsigned char arena[arena_size];
};

static bool register_ops(nova_wake_model *model)
{
    auto &r = model->resolver;
    return r.AddAssignVariable() == kTfLiteOk && r.AddCallOnce() == kTfLiteOk &&
        r.AddConcatenation() == kTfLiteOk && r.AddConv2D() == kTfLiteOk &&
        r.AddDepthwiseConv2D() == kTfLiteOk && r.AddFullyConnected() == kTfLiteOk &&
        r.AddLogistic() == kTfLiteOk && r.AddQuantize() == kTfLiteOk &&
        r.AddReadVariable() == kTfLiteOk && r.AddReshape() == kTfLiteOk &&
        r.AddSplitV() == kTfLiteOk && r.AddStridedSlice() == kTfLiteOk &&
        r.AddVarHandle() == kTfLiteOk;
}

static bool valid_tensors(tflite::MicroInterpreter *interpreter)
{
    if (interpreter->inputs_size() != 1 || interpreter->outputs_size() != 1) {
        return false;
    }
    const TfLiteTensor *in = interpreter->input(0);
    const TfLiteTensor *out = interpreter->output(0);
    return in && out && in->dims && out->dims && in->type == kTfLiteInt8 &&
        out->type == kTfLiteUInt8 && in->dims->size == 3 && in->dims->data[0] == 1 &&
        in->dims->data[1] == 3 && in->dims->data[2] == 40 && out->dims->size == 2 &&
        out->dims->data[0] == 1 && out->dims->data[1] == 1 &&
        std::fabs(in->params.scale - 0.101960786f) <= 1e-6f &&
        in->params.zero_point == -128 && std::fabs(out->params.scale - 1.0f / 256) <= 1e-6f &&
        out->params.zero_point == 0 && in->data.int8 && out->data.uint8;
}

nova_wake_model *nova_wake_model_create(void)
{
    void *memory = heap_caps_aligned_alloc(16, sizeof(nova_wake_model),
                                           MALLOC_CAP_SPIRAM | MALLOC_CAP_8BIT);
    if (!memory) {
        ESP_LOGE(tag, "Cannot allocate wake model");
        return nullptr;
    }
    auto *model = new (memory) nova_wake_model{};
    const auto *flat_model = tflite::GetModel(wake_data);
    auto *allocator = tflite::MicroAllocator::Create(model->arena, arena_size);
    if (flat_model->version() != TFLITE_SCHEMA_VERSION || !allocator || !register_ops(model)) {
        ESP_LOGE(tag, "Cannot initialize wake model");
        nova_wake_model_destroy(model);
        return nullptr;
    }
    model->variables = tflite::MicroResourceVariables::Create(allocator, 20);
    if (!model->variables) {
        ESP_LOGE(tag, "Cannot allocate wake variables");
        nova_wake_model_destroy(model);
        return nullptr;
    }
    model->interpreter = new (model->interpreter_storage)
        tflite::MicroInterpreter(flat_model, model->resolver, allocator, model->variables);
    if (model->interpreter->initialization_status() != kTfLiteOk ||
        model->interpreter->AllocateTensors() != kTfLiteOk || !valid_tensors(model->interpreter)) {
        ESP_LOGE(tag, "Invalid wake model or tensors");
        nova_wake_model_destroy(model);
        return nullptr;
    }
    return model;
}

int nova_wake_model_reset(nova_wake_model *model)
{
    // CALL_ONCE remains marked as run; ResetAll restores each quantized zero point.
    if (!model || model->interpreter->Reset() != kTfLiteOk ||
        model->variables->ResetAll() != kTfLiteOk) {
        ESP_LOGE(tag, "Cannot reset wake model");
        return 0;
    }
    return 1;
}

int nova_wake_model_invoke(nova_wake_model *model, const int8_t input[120], uint8_t *output)
{
    if (!model || !input || !output) {
        ESP_LOGE(tag, "Invalid wake invocation");
        return 0;
    }
    std::memcpy(model->interpreter->input(0)->data.int8, input, 120);
    if (model->interpreter->Invoke() != kTfLiteOk) {
        ESP_LOGE(tag, "Wake invocation failed");
        return 0;
    }
    *output = model->interpreter->output(0)->data.uint8[0];
    return 1;
}

size_t nova_wake_model_arena_used(const nova_wake_model *model)
{
    return model ? model->interpreter->arena_used_bytes() : 0;
}

void nova_wake_model_destroy(nova_wake_model *model)
{
    if (model) {
        if (model->interpreter) {
            model->interpreter->~MicroInterpreter();
        }
        model->~nova_wake_model();
        heap_caps_free(model);
    }
}
