#!/usr/bin/env bash
# Payload and digest are appended by scripts/installer-gpui-linux.sh.
set -euo pipefail
umask 077
launch=1
case ${1:-} in
    --update)
        [[ ${2:-} =~ ^[1-9][0-9]*$ ]] || exit 2
        for ((attempt=0;attempt<300;attempt++)); do
            if ! kill -0 "$2" 2>/dev/null; then break; fi
            sleep 0.1
        done
        if kill -0 "$2" 2>/dev/null; then echo "BlackPearl is still running." >&2; exit 1; fi
        ;;
    --no-launch) launch=0 ;;
    '') ;;
    *) echo "Usage: $0 [--no-launch]" >&2; exit 2 ;;
esac
[[ $HOME = /* && $HOME != / ]] || { echo "A user home directory is required." >&2; exit 1; }
parent="$HOME/.local/opt"
product='@PRODUCT@'
app="$parent/$product"
desktop="${XDG_DATA_HOME:-$HOME/.local/share}/applications"
[[ $desktop = /* ]] || exit 2
mkdir -p -- "$parent" "$desktop"
if [[ -L $app || ( -e $app && ! -f $app/.gpui-install ) ]]; then
    echo "Choose a different location for the existing folder at $app before installing." >&2
    exit 1
fi
work=$(mktemp -d "$parent/.blackpearl.XXXXXXXX")
# shellcheck disable=SC2329 # Invoked by the EXIT trap.
cleanup() {
    if [[ -d $work/previous && ! -e $app ]]; then
        mv -T -- "$work/previous" "$app" || return 1
    fi
    rm -rf -- "$work"
}
trap cleanup EXIT
offset=$(awk '/^__BLACKPEARL_ARCHIVE__$/ {print NR+1; exit}' "$0")
tail -n +"$offset" -- "$0" > "$work/payload.tar.gz"
if [[ $(sha256sum < "$work/payload.tar.gz" | cut -d ' ' -f 1) != '@DIGEST@' ]]; then
    echo "The BlackPearl installer is damaged. Please download it again." >&2
    exit 1
fi
mkdir "$work/new"
tar -xzf "$work/payload.tar.gz" -C "$work/new" --no-same-owner
test -x "$work/new/blackpearl"
# Check before replacing the previous installation. A machine with an
# older runtime cannot load the new executable or all of its helpers.
read -r required < "$work/new/minimum-glibc.txt"
if runtime=$(getconf GNU_LIBC_VERSION 2>/dev/null) && [[ $runtime == "glibc "* ]]; then
    if ! printf '%s\n' "$required" "${runtime#glibc }" | sort -VC; then
        echo "BlackPearl requires glibc $required or newer. This system has $runtime. No changes installed." >&2
        exit 1
    fi
else
    echo "Could not check the system runtime. BlackPearl requires glibc $required or newer." >&2
fi
# A per-user install cannot ask the system package manager to provide
# codecs and tools. Check for the common missing ones before replacement.
if [[ $product == BlackPearl ]]; then
    missing=()
    if ! command -v ffmpeg >/dev/null || ! command -v ffprobe >/dev/null; then missing+=(ffmpeg); fi
    if ! command -v tesseract >/dev/null; then missing+=(tesseract-ocr); fi
    if command -v ldconfig >/dev/null && ! ldconfig -p | grep -F 'libmpv.so.2 ' >/dev/null; then
        missing+=(libmpv2)
    fi
    if (( ${#missing[@]} )); then
        echo "Some playback or subtitle tools appear to be missing. On Ubuntu, install them with" >&2
        echo "  sudo apt install ${missing[*]}" >&2
    fi
fi
printf '%s\n' '@VERSION@' > "$work/new/.gpui-install"
# Quote the executable for desktop-entry syntax, including its field codes.
execpath=$(printf '%s' "$app/blackpearl" | sed 's/[%]/%%/g; s/["$`\\]/\\\\&/g')
cat > "$work/shortcut" <<EOF
[Desktop Entry]
Type=Application
Name=@TITLE@
Exec="$execpath" %f
Icon=$app/BlackPearl.png
Terminal=false
Categories=AudioVideo;Player;Video;
MimeType=video/mp4;video/x-matroska;video/x-msvideo;video/x-ms-wmv;video/mpeg;video/quicktime;video/webm;video/ogg;audio/mpeg;audio/flac;audio/ogg;audio/wav;
EOF
if [[ -e $app ]]; then mv -T -- "$app" "$work/previous"; fi
mv -T -- "$work/new" "$app"
if ! mv -T -- "$work/shortcut" "$desktop/$product.desktop"; then
    # Leave the original program in place if the desktop entry cannot be updated.
    mv -T -- "$app" "$work/new"
    exit 1
fi
if command -v update-desktop-database >/dev/null; then update-desktop-database "$desktop" || true; fi
echo "Installed @TITLE@ @VERSION@ in $app"
if (( launch )); then "$app/blackpearl" </dev/null >/dev/null 2>&1 & fi
exit 0
# shellcheck disable=SC2317 # Payload marker read by awk.
__BLACKPEARL_ARCHIVE__
