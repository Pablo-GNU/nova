# Microfrontend sources

From pymicro-features 2.0.2, commit 96bd69cfad79aa67697e176570d3dd87052c3def.
TensorFlow sources are Apache-2.0; see LICENSE.

One necessary change: `tensorflow/lite/experimental/microfrontend/lib/filterbank_util.cc`
checks the work-buffer allocation, so initialization fails safely instead of dereferencing NULL.

## Files

- LICENSE
- kissfft/_kiss_fft_guts.h
- kissfft/kiss_fft.cc
- kissfft/kiss_fft.h
- kissfft/tools/kiss_fftr.cc
- kissfft/tools/kiss_fftr.h
- tensorflow/lite/experimental/microfrontend/lib/bits.h
- tensorflow/lite/experimental/microfrontend/lib/fft.cc
- tensorflow/lite/experimental/microfrontend/lib/fft.h
- tensorflow/lite/experimental/microfrontend/lib/fft_util.cc
- tensorflow/lite/experimental/microfrontend/lib/fft_util.h
- tensorflow/lite/experimental/microfrontend/lib/filterbank.cc
- tensorflow/lite/experimental/microfrontend/lib/filterbank.h
- tensorflow/lite/experimental/microfrontend/lib/filterbank_util.cc
- tensorflow/lite/experimental/microfrontend/lib/filterbank_util.h
- tensorflow/lite/experimental/microfrontend/lib/frontend.cc
- tensorflow/lite/experimental/microfrontend/lib/frontend.h
- tensorflow/lite/experimental/microfrontend/lib/frontend_util.cc
- tensorflow/lite/experimental/microfrontend/lib/frontend_util.h
- tensorflow/lite/experimental/microfrontend/lib/kiss_fft_common.h
- tensorflow/lite/experimental/microfrontend/lib/kiss_fft_int16.cc
- tensorflow/lite/experimental/microfrontend/lib/kiss_fft_int16.h
- tensorflow/lite/experimental/microfrontend/lib/log_lut.cc
- tensorflow/lite/experimental/microfrontend/lib/log_lut.h
- tensorflow/lite/experimental/microfrontend/lib/log_scale.cc
- tensorflow/lite/experimental/microfrontend/lib/log_scale.h
- tensorflow/lite/experimental/microfrontend/lib/log_scale_util.cc
- tensorflow/lite/experimental/microfrontend/lib/log_scale_util.h
- tensorflow/lite/experimental/microfrontend/lib/noise_reduction.cc
- tensorflow/lite/experimental/microfrontend/lib/noise_reduction.h
- tensorflow/lite/experimental/microfrontend/lib/noise_reduction_util.cc
- tensorflow/lite/experimental/microfrontend/lib/noise_reduction_util.h
- tensorflow/lite/experimental/microfrontend/lib/pcan_gain_control.cc
- tensorflow/lite/experimental/microfrontend/lib/pcan_gain_control.h
- tensorflow/lite/experimental/microfrontend/lib/pcan_gain_control_util.cc
- tensorflow/lite/experimental/microfrontend/lib/pcan_gain_control_util.h
- tensorflow/lite/experimental/microfrontend/lib/window.cc
- tensorflow/lite/experimental/microfrontend/lib/window.h
- tensorflow/lite/experimental/microfrontend/lib/window_util.cc
- tensorflow/lite/experimental/microfrontend/lib/window_util.h

## KissFFT licence notice

```
/*
Copyright (c) 2003-2010, Mark Borgerding

All rights reserved.

Redistribution and use in source and binary forms, with or without modification, are permitted provided that the following conditions are met:

    * Redistributions of source code must retain the above copyright notice, this list of conditions and the following disclaimer.
    * Redistributions in binary form must reproduce the above copyright notice, this list of conditions and the following disclaimer in the documentation and/or other materials provided with the distribution.
    * Neither the author nor the names of any contributors may be used to endorse or promote products derived from this software without specific prior written permission.

THIS SOFTWARE IS PROVIDED BY THE COPYRIGHT HOLDERS AND CONTRIBUTORS "AS IS" AND ANY EXPRESS OR IMPLIED WARRANTIES, INCLUDING, BUT NOT LIMITED TO, THE IMPLIED WARRANTIES OF MERCHANTABILITY AND FITNESS FOR A PARTICULAR PURPOSE ARE DISCLAIMED. IN NO EVENT SHALL THE COPYRIGHT OWNER OR CONTRIBUTORS BE LIABLE FOR ANY DIRECT, INDIRECT, INCIDENTAL, SPECIAL, EXEMPLARY, OR CONSEQUENTIAL DAMAGES (INCLUDING, BUT NOT LIMITED TO, PROCUREMENT OF SUBSTITUTE GOODS OR SERVICES; LOSS OF USE, DATA, OR PROFITS; OR BUSINESS INTERRUPTION) HOWEVER CAUSED AND ON ANY THEORY OF LIABILITY, WHETHER IN CONTRACT, STRICT LIABILITY, OR TORT (INCLUDING NEGLIGENCE OR OTHERWISE) ARISING IN ANY WAY OUT OF THE USE OF THIS SOFTWARE, EVEN IF ADVISED OF THE POSSIBILITY OF SUCH DAMAGE.
*/
```
