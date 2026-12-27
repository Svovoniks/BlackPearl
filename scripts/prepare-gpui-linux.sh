#!/usr/bin/env bash
# Run on Ubuntu 24.04 x86-64 alongside the Rust desktop build. Cache downloads
# only by digest and compile the native helpers on the same glibc baseline.
set -euo pipefail
cd "$(dirname "$0")/.."
[[ $(uname -sm) == 'Linux x86_64' ]] || { echo 'Build the Linux media kit on Linux x86-64.' >&2; exit 1; }
media=${1:-.tools/linux-media}
cache=.tools/language
native=.tools/linux-native
mkdir -p -- "$cache" "$native" "$media"
work=$(mktemp -d "$native/build.XXXXXXXX")
trap 'rm -rf -- "$work"' EXIT

python3 scripts/prepare-gpui-language.py linux "$media" --cache "$cache"
python3 scripts/prepare-gpui-language.py linux "$media" --cache "$cache" --voice
python3 scripts/prepare-gpui-language.py linux "$media" --cache "$cache" --helpers

# Same portable sources as src/native/rnnoise/build.cmd. The release tarball
# omits the Opus headers required for its optional x86 runtime dispatch.
tar -xzf "$cache/rnnoise-0.2.tar.gz" -C "$work"
rn="$work/rnnoise-0.2"
cc -shared -O3 -fPIC -DRNNOISE_BUILD -I"$rn/include" -I"$rn/src" \
   "$rn/src/"{denoise,rnn,pitch,kiss_fft,celt_lpc,nnet,nnet_default,parse_lpcnet_weights,rnnoise_data,rnnoise_tables}.c \
   -Wl,-z,defs -lm -o "$media/librnnoise.so"

# Disable host-specific instructions so the CLI also runs on non-AVX CPUs.
tar -xzf "$cache/whisper.cpp-1.7.6.tar.gz" -C "$work"
whisper="$work/whisper.cpp-1.7.6"
cmake -S "$whisper" -B "$work/build" -DCMAKE_BUILD_TYPE=Release \
    -DBUILD_SHARED_LIBS=OFF -DWHISPER_BUILD_TESTS=OFF -DWHISPER_BUILD_SERVER=OFF \
    -DGGML_NATIVE=OFF -DGGML_OPENMP=OFF -DGGML_SSE42=OFF -DGGML_AVX=OFF \
    -DGGML_AVX2=OFF -DGGML_FMA=OFF -DGGML_F16C=OFF -DGGML_BMI2=OFF \
    -DCMAKE_EXE_LINKER_FLAGS="${LDFLAGS:-} -static-libgcc -static-libstdc++ -s"
cmake --build "$work/build" --parallel "${CMAKE_BUILD_PARALLEL_LEVEL:-4}" --target whisper-cli
install -m 755 "$work/build/bin/whisper-cli" "$media/whisper-cli"

cargo build --locked --release --manifest-path src/native/deepfilter/Cargo.toml --target-dir "$native/target"
install -m 755 "$native/target/release/libdeepfilter.so" "$media/libdeepfilter.so"
