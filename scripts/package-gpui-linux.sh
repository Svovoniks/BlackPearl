#!/usr/bin/env bash
# Stage a portable Linux payload. The system provides libmpv, FFmpeg and
# the desktop libraries. Include the staged offline models and voice filters.
set -euo pipefail
umask 022
cd "$(dirname "$0")/.."
project=src/BlackPearl.Gpui
exe=${1:-"$project/target/debug/blackpearl"}
media=${2:-}
output=${3:-artifacts/BlackPearl-GPUI-linux-x64.tar.gz}
[[ $output == *.tar.gz ]] || { echo 'Choose a .tar.gz output file.' >&2; exit 1; }
check_binary() {
    if [[ ! -x $1 ]] || ! LC_ALL=C file -Lb "$1" | grep -q 'ELF 64-bit .*x86-64'; then
        echo "Expected a Linux x64 executable at $1" >&2
        exit 1
    fi
}
check_binary "$exe"
stable=0
if [[ ${4:-} == --stable ]]; then
    stable=1
    # Stable builds always carry the complete media kit. The optional
    # branches below let developers build smaller preview bundles.
    [[ -d $media && -d $media/tessdata ]] || { echo 'Run scripts/prepare-gpui-linux.sh first.' >&2; exit 1; }
    for part in libcld3.so libwebrtc-apm.so silero_vad.onnx librnnoise.so libdeepfilter.so; do
        [[ -f $media/$part ]] || { echo "Missing release component: $part" >&2; exit 1; }
    done
fi
mkdir -p "$(dirname "$output")"
stage=$(mktemp -d "$(dirname "$output")/.gpui.XXXXXX")
trap 'rm -rf -- "$stage"' EXIT
mkdir "$stage/app"
cp "$exe" "$stage/app/blackpearl"
cp src/BlackPearl.Desktop/Assets/BlackPearl.png "$stage/app/"
cp "$project/LICENSE-gpui" "$stage/app/"
if (( stable )); then
    cp packaging/BlackPearl-Linux-NOTICES.md "$stage/app/THIRD-PARTY-NOTICES.md"
else
    cp "$project/README.md" "$stage/app/"
fi
if [[ -n $media ]]; then
    model=ggml-tiny-q5_1.bin
    hash=818710568da3ca15689e31a743197b520007872ff9576237bda97bd1b469c3d7
    check_binary "$media/whisper-cli"
    echo "$hash  $media/$model" | sha256sum --check
    mkdir "$stage/app/Models" "$stage/app/media-licenses"
    cp "$media/whisper-cli" "$stage/app/"
    cp "$media/$model" "$stage/app/Models/"
    cp "$media/LICENSE-whisper-cpp.txt" src/BlackPearl.Desktop/Models/LICENSE-whisper.txt "$stage/app/media-licenses/"
    if [[ -f $media/libcld3.so ]]; then
        echo "6173b8fb6501ee0bbac4db8f09ea5b61f28a37c5c69d85b89ab3665a5cf67cc5  $media/libcld3.so" | sha256sum --check
        cp "$media/libcld3.so" "$stage/app/"
        cp "$media/LICENSE-CLD3.txt" src/BlackPearl.Desktop/Models/LICENSE-tesseract.txt "$stage/app/media-licenses/"
    fi
    if [[ -d $media/tessdata ]]; then
        mkdir "$stage/app/Models/tessdata"
        while read -r digest file; do
            echo "$digest  $media/tessdata/$file" | sha256sum --check
            cp "$media/tessdata/$file" "$stage/app/Models/tessdata/"
        done < scripts/gpui-tessdata.sha256
        cp src/BlackPearl.Desktop/Models/LICENSE-tesseract.txt "$stage/app/media-licenses/"
    fi
    if [[ -f $media/libwebrtc-apm.so ]]; then
        echo "18f83de645f06a991e650bbb4549f6e01f323132f287bb6c42f11b2c9e11cc25  $media/libwebrtc-apm.so" | sha256sum --check
        cp "$media/libwebrtc-apm.so" "$stage/app/"
        cp src/BlackPearl.Desktop/Models/LICENSE-webrtc.txt "$stage/app/media-licenses/"
        if (( stable )) || [[ -f $media/LICENSE-soundflow.txt ]]; then
            cp "$media/"{LICENSE,NOTICE}-soundflow.txt "$stage/app/media-licenses/"
        fi
    fi
    if [[ -f $media/silero_vad.onnx ]]; then
        echo "1a153a22f4509e292a94e67d6f9b85e8deb25b4988682b7e174c65279d8788e3  $media/silero_vad.onnx" | sha256sum --check
        echo "a96f132e5eb5ca04e23a7d2fc1078fb95aa591e8d71d0f237702ece3a1e0f4ea  $media/libonnxruntime.so" | sha256sum --check
        echo "086ec1d5388f64153d9c63470d126693db9a182c8ce236d3a1119068471b8a0d  $media/libonnxruntime_providers_shared.so" | sha256sum --check
        cp "$media/silero_vad.onnx" "$stage/app/Models/"
        cp "$media/libonnxruntime.so" "$media/libonnxruntime_providers_shared.so" "$stage/app/"
        cp "$media/"{LICENSE,NOTICE}-onnxruntime.txt src/BlackPearl.Desktop/Models/LICENSE-silero.txt "$stage/app/media-licenses/"
    fi
    for filter in rnnoise deepfilter; do
        file="lib$filter.so"
        [[ -f $media/$file ]] || continue
        check_binary "$media/$file"
        cp "$media/$file" "$stage/app/"
        license=$filter
        if [[ $filter == deepfilter ]]; then license=deepfilternet; fi
        cp "src/BlackPearl.Desktop/Models/LICENSE-$license.txt" "$stage/app/media-licenses/"
    done
fi
# A newer build host can raise the minimum glibc in a helper or a filter
# independently of the main executable. Check the staged files and skip
# optional (weak) imports, such as Rust's pidfd_spawnp on older systems.
shopt -s nullglob
binaries=("$stage/app/blackpearl" "$stage/app/"*.so)
if [[ -f $stage/app/whisper-cli ]]; then binaries+=("$stage/app/whisper-cli"); fi
minimum=$(
    LC_ALL=C readelf --wide --version-info "${binaries[@]}" |
        awk '$2 == "Name:" && $3 ~ /^GLIBC_[0-9]/ && $5 != "WEAK" { print substr($3, 7) }' |
        sort -Vu | tail -n 1
)
[[ $minimum =~ ^[0-9]+([.][0-9]+)+$ ]] || { echo 'Could not determine required glibc.' >&2; exit 1; }
echo "Bundled binaries require glibc $minimum or newer."
if [[ -n ${BLACKPEARL_MAX_GLIBC:-} ]]; then
    [[ $BLACKPEARL_MAX_GLIBC =~ ^[0-9]+([.][0-9]+)+$ ]] || { echo 'Invalid BLACKPEARL_MAX_GLIBC.' >&2; exit 1; }
    if ! printf '%s\n' "$minimum" "$BLACKPEARL_MAX_GLIBC" | sort -VC; then
        echo "The package exceeds the requested glibc target of $BLACKPEARL_MAX_GLIBC." >&2
        exit 1
    fi
fi
printf '%s\n' "$minimum" > "$stage/app/minimum-glibc.txt"
tar --sort=name --mtime="@${SOURCE_DATE_EPOCH:-0}" --owner=0 --group=0 --numeric-owner \
    -czf "$stage/payload.tar.gz" -C "$stage/app" .
mv "$stage/payload.tar.gz" "$output"
sha256sum "$output"
