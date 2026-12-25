#!/usr/bin/env bash
# Package the local Linux preview. The system provides libmpv, FFmpeg and
# the desktop libraries. Add optional offline speech detection as one unit.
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
fi
tar --owner=0 --group=0 --numeric-owner -czf "$stage/preview.tar.gz" -C "$stage/app" .
mv "$stage/preview.tar.gz" "$output"
sha256sum "$output"
