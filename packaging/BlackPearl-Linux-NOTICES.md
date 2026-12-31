# BlackPearl for Linux

The Linux x64 app uses [GPUI 0.3.0](https://github.com/zed-industries/zed).
See `LICENSE-gpui` and the `media-licenses` folder beside the executable.
The source tree records the Rust dependencies in `src/BlackPearl.Gpui/Cargo.lock`
and `src/native/deepfilter/Cargo.lock`.

## Playback and language detection

Your distribution provides [libmpv](https://mpv.io/), [FFmpeg and FFprobe](https://ffmpeg.org/),
[Tesseract](https://github.com/tesseract-ocr/tesseract), and [Opus](https://opus-codec.org/).
BlackPearl includes the following components for offline language detection.

| Component | Version and source |
| --- | --- |
| Spoken language recognition | [whisper.cpp 1.7.6](https://github.com/ggml-org/whisper.cpp/tree/v1.7.6) with the [Tiny Q5_1 model](https://huggingface.co/ggerganov/whisper.cpp/tree/5359861c739e955e79d9a303bcbc70fb988958b1) |
| Subtitle language recognition | [Panlingo 0.8.1](https://github.com/gluschenko/panlingo) and [Google CLD3](https://github.com/google/cld3) |
| Image subtitles | [Twelve Tesseract script models](https://github.com/tesseract-ocr/tessdata_fast/tree/87416418657359cb625c412a48b6e1d6d41c29bd) with their LSTM dictionaries removed |

## Room audio

| Component | Version and source |
| --- | --- |
| Echo cancellation | [WebRTC audio processing](https://gitlab.freedesktop.org/pulseaudio/webrtc-audio-processing) via [SoundFlow.Extensions.WebRtc.Apm 1.4.0](https://www.nuget.org/packages/SoundFlow.Extensions.WebRtc.Apm/1.4.0) |
| Noise reduction | [RNNoise 0.2](https://github.com/xiph/rnnoise/releases/tag/v0.2) and [DeepFilterNet 3](https://github.com/Rikorose/DeepFilterNet/tree/d375b2d8309e0935d165700c91da9de862a99c31) |
| Speech detection | [Silero VAD](https://github.com/snakers4/silero-vad/tree/5cd7945676eb32225748052e2e6a0580e4686a08) and [ONNX Runtime 1.31.1](https://github.com/microsoft/onnxruntime) |

## Metadata and artwork

This application uses TMDB and the TMDB APIs but is not endorsed, certified,
or otherwise approved by TMDB. [JustWatch](https://www.justwatch.com/) supplies
streaming provider data through TMDB. [TVmaze](https://www.tvmaze.com/api#licensing)
provides series data under CC BY-SA. Other sources include Wikipedia and
[AniDB](https://anidb.net/api/anime-titles.xml.gz). Artwork retains its original
attribution and license.

My Camera map data © [OpenStreetMap contributors](https://www.openstreetmap.org/copyright),
licensed under the Open Database License (ODbL).
