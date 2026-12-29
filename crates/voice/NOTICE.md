# Origin of the voice

This crate began as the voice of [Exolynk](https://exolynk.com) and was adapted for Maisbot.

## Models

The models are not part of this repository. The hub loads them when somebody uses the voice for the first time.
Each folder of the source contains the license as `LICENSE.txt`.

- **Speech output:** [Pocket TTS](https://huggingface.co/kyutai/pocket-tts-without-voice-cloning) by Kyutai,
  [CC BY 4.0](https://creativecommons.org/licenses/by/4.0/legalcode). Changed by Exolynk: weights reduced to 8 bit or
  rounded more coarsely, parts for imitating other voices left out, numbers of the voice "juergen" shortened.
- **Speech recognition:** [Nemotron 3.5 ASR Streaming 0.6B](https://huggingface.co/nvidia/nemotron-3.5-asr-streaming-0.6b)
  by NVIDIA, [OpenMDW-1.1](https://openmdw.ai/license/1-1/), based on the 4 bit version by onnx-community. Changed by
  Exolynk: weights rounded more coarsely, graphs adapted to another engine.

Neither Kyutai nor NVIDIA endorses Maisbot or these changes.

## Code

`src/speech/engine.rs` follows `ptts-wasm` by Gradium, which is available under this license:

> Permission is hereby granted, free of charge, to any
> person obtaining a copy of this software and associated
> documentation files (the "Software"), to deal in the
> Software without restriction, including without
> limitation the rights to use, copy, modify, merge,
> publish, distribute, sublicense, and/or sell copies of
> the Software, and to permit persons to whom the Software
> is furnished to do so, subject to the following
> conditions:
>
> The above copyright notice and this permission notice
> shall be included in all copies or substantial portions
> of the Software.
>
> THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF
> ANY KIND, EXPRESS OR IMPLIED, INCLUDING BUT NOT LIMITED
> TO THE WARRANTIES OF MERCHANTABILITY, FITNESS FOR A
> PARTICULAR PURPOSE AND NONINFRINGEMENT. IN NO EVENT
> SHALL THE AUTHORS OR COPYRIGHT HOLDERS BE LIABLE FOR ANY
> CLAIM, DAMAGES OR OTHER LIABILITY, WHETHER IN AN ACTION
> OF CONTRACT, TORT OR OTHERWISE, ARISING FROM, OUT OF OR
> IN CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER
> DEALINGS IN THE SOFTWARE.
