#!/usr/bin/env bash
# Package the local Linux preview. The system provides libmpv, FFmpeg and
# the desktop libraries. Include the staged offline models and voice filters.
set -euo pipefail
cd "$(dirname "$0")/.."
project=src/BlackPearl.Gpui
exe=${1:-"$project/target/debug/blackpearl"}
media=${2:-}
output=${3:-artifacts/BlackPearl-GPUI-linux-x64.tar.gz}
[[ $output == *.tar.gz ]] || { echo 'Choose a .tar.gz output file.' >&2; exit 1; }
check_binary() {
    [[ -x $1 ]] && LC_ALL=C file -b "$1" | grep -q 'ELF 64-bit .*x86-64' || {
        echo "Expected a Linux x64 executable at $1" >&2; exit 1;
    }
}
check_binary "$exe"
mkdir -p "$(dirname "$output")"
stage=$(mktemp -d "$(dirname "$output")/.gpui.XXXXXX")
trap 'rm -rf -- "$stage"' EXIT
mkdir "$stage/app"
cp "$exe" "$stage/app/blackpearl"
cp src/BlackPearl.Desktop/Assets/BlackPearl.png "$stage/app/"
cp "$project/README.md" "$project/LICENSE-gpui" "$stage/app/"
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
tar --owner=0 --group=0 --numeric-owner -czf "$stage/preview.tar.gz" -C "$stage/app" .
mv "$stage/preview.tar.gz" "$output"
sha256sum "$output"
