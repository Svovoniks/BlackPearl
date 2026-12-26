# BlackPearl for Windows

The Windows x64 application uses [GPUI 0.3.0](https://github.com/zed-industries/zed) and Rust.
The BlackPearl source tree records exact dependency versions in
`src/BlackPearl.Gpui/Cargo.lock` and `src/native/deepfilter/Cargo.lock`.
See `LICENSE-gpui` and the accompanying `media-licenses` directory.

## Playback and media processing

| Component | Version and source |
| --- | --- |
| libmpv, loaded at playback time | [mpv revision afd386480c](https://github.com/mpv-player/mpv/tree/afd386480c), [Windows x64 build and build scripts](https://github.com/shinchiro/mpv-winbuild-cmake/releases/tag/20261210). The upstream copyright notice, GPL and LGPL texts are included. |
| Vulkan loader, x64 | [LunarG Vulkan Runtime 1.4.341.0](https://sdk.lunarg.com/sdk/download/1.4.341.0/windows/vulkan-runtime-components.zip), [Khronos loader source](https://github.com/KhronosGroup/Vulkan-Loader/tree/vulkan-sdk-1.4.341.0) |
| FFmpeg and FFprobe, separate programs for conversion and track analysis | [FFmpeg 9.1](https://ffmpeg.org/), [Gyan essentials build](https://github.com/GyanD/codexffmpeg/releases/tag/9.1), [build information](https://www.gyan.dev/ffmpeg/builds/). The unmodified executables include support for x264 and libass. |
| Whisper CLI and Tiny model for spoken language identification | [whisper.cpp 1.7.6](https://github.com/ggml-org/whisper.cpp/tree/v1.7.6), [Tiny Q5_1](https://huggingface.co/ggerganov/whisper.cpp/tree/5359861c739e955e79d9a303bcbc70fb988958b1) |
| Subtitle language identification | [Panlingo 0.8.1](https://github.com/gluschenko/panlingo) and [Google CLD3](https://github.com/google/cld3) |
| Image subtitle recognition | [TesseractOCR 5.5.2](https://github.com/Sicos1977/TesseractOCR), [Tesseract 5.5](https://github.com/tesseract-ocr/tesseract), [Leptonica 1.85](https://github.com/DanBloomberg/leptonica), [twelve script models](https://github.com/tesseract-ocr/tessdata_fast/tree/87416418657359cb625c412a48b6e1d6d41c29bd) with their LSTM word lists removed |

## Room audio

| Component | Version and source |
| --- | --- |
| Echo cancellation | [WebRTC audio processing 2.1](https://gitlab.freedesktop.org/pulseaudio/webrtc-audio-processing) via [SoundFlow.Extensions.WebRtc.Apm 1.4.0](https://www.nuget.org/packages/SoundFlow.Extensions.WebRtc.Apm/1.4.0) |
| Noise reduction | [RNNoise 0.2](https://github.com/xiph/rnnoise/releases/tag/v0.2), [DeepFilterNet 3](https://github.com/Rikorose/DeepFilterNet/tree/d375b2d8309e0935d165700c91da9de862a99c31) |
| Speech detection | [Silero VAD 6.2.3](https://github.com/snakers4/silero-vad/tree/5cd7945676eb32225748052e2e6a0580e4686a08), [ONNX Runtime 1.31.1](https://github.com/microsoft/onnxruntime) |

The application includes x64 Microsoft Visual C++ runtime libraries.
`native-runtime.json` records their source, version and package digest.

## Metadata and artwork

This application uses TMDB and the TMDB APIs but is not endorsed, certified,
or otherwise approved by TMDB. [JustWatch](https://www.justwatch.com/)
supplies streaming provider data through TMDB.
[TVmaze](https://www.tvmaze.com/api#licensing) provides series data under CC BY-SA.
Other sources include Wikipedia and [AniDB](https://anidb.net/api/anime-titles.xml.gz).
Artwork retains its original attribution and license.
