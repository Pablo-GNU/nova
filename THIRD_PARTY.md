# Third-party material

This inventory covers identified material present in the repository, not dependencies downloaded by Cargo or npm. Nova's MIT license does not replace the licenses below; retain the applicable notices in source and binary distributions.

| Repository path | Origin and license | License text |
| --- | --- | --- |
| [`firmware/esp32/components/ui/font_data.c`](firmware/esp32/components/ui/font_data.c) | Spleen bitmap font by Frederic Cambus, source commit `90c18a980b5ceec5522a7b803e14b45753e1acc3`; BSD-2-Clause. | [`LICENSE.spleen`](firmware/esp32/components/ui/LICENSE.spleen) |
| [`firmware/esp32/components/ui/assets/comic_fonts.c`](firmware/esp32/components/ui/assets/comic_fonts.c) | Glyphs generated from Noto Sans Bold, ExtraBold and Black by the [asset generator](firmware/esp32/tools/make_ui_assets.py); SIL OFL 1.1. | [`LICENSE.font`](firmware/esp32/components/ui/LICENSE.font); also [`assets/OFL.txt`](firmware/esp32/components/ui/assets/OFL.txt) |
| [`firmware/esp32/components/wake/frontend/tensorflow/`](firmware/esp32/components/wake/frontend/tensorflow/) | TensorFlow microfrontend, via pymicro-features 2.0.2, commit `96bd69cfad79aa67697e176570d3dd87052c3def`; Apache-2.0. The allocation check modification is documented in the frontend README. | [`LICENSE`](firmware/esp32/components/wake/frontend/LICENSE) and [frontend README](firmware/esp32/components/wake/frontend/README.md) |
| [`firmware/esp32/components/wake/frontend/kissfft/`](firmware/esp32/components/wake/frontend/kissfft/) | KissFFT, via pymicro-features; BSD-3-Clause. | [KissFFT notice](firmware/esp32/components/wake/frontend/README.md#kissfft-licence-notice) |
| [`docs/assets/brand/rose.png`](docs/assets/brand/rose.png) | Gentle-AI, Gentleman Programming; MIT. | [Rose notice](docs/assets/brand/LICENSE-rose.txt) |
| [`firmware/esp32/components/wake/model/wake.tflite`](firmware/esp32/components/wake/model/wake.tflite) | Nova's trained multi-phrase wake model, made with microWakeWord and third-party training inputs; CC BY-NC-SA 4.0, non-commercial use only. A firmware image containing this model is likewise not for commercial use. See [model provenance](firmware/esp32/components/wake/model/README.md). | [Model license](firmware/esp32/components/wake/model/LICENSE); [recorded input terms](firmware/esp32/wake/README.md#sources-and-licenses). |
