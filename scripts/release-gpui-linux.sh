#!/usr/bin/env bash
# Package the same stable-desktop release for APT and the per-user updater.
# Test both artifacts in scratch before exposing them to the release workflow.
set -euo pipefail
cd "$(dirname "$0")/.."
exe=${1:-src/BlackPearl.Gpui/target/release/blackpearl}
media=${2:-.tools/linux-media}
out=${3:-artifacts}
version=$(sed -n 's|.*<Version>\([0-9.]*\)</Version>.*|\1|p' Directory.Build.props)
[[ $version =~ ^[0-9]+\.[0-9]+\.[0-9]+$ ]]
export BLACKPEARL_MAX_GLIBC=2.39
SOURCE_DATE_EPOCH=${SOURCE_DATE_EPOCH:-$(git log -1 --format=%ct)}
export SOURCE_DATE_EPOCH
mkdir -p -- "$out"
work=$(mktemp -d "$(realpath "$out")/.linux-release.XXXXXXXX")
trap 'rm -rf -- "$work"' EXIT
export HOME="$work/test home"
export XDG_DATA_HOME="$HOME/.local/share"
mkdir -p "$XDG_DATA_HOME"
if ! label=$("$exe" --version) || [[ $label != "BlackPearl $version" ]]; then
    echo "Expected BlackPearl $version. Rebuild with --release --features stable-desktop." >&2
    exit 1
fi
payload="$work/app.tar.gz"
bash scripts/package-gpui-linux.sh "$exe" "$media" "$payload" --stable
bash scripts/installer-gpui-linux.sh --stable-payload "$payload" "$work"
bash scripts/package-gpui-deb.sh --stable-payload "$payload" "$work"
installer="$work/BlackPearl-Setup-$version-linux-x64.run"
deb="$work/blackpearl_${version}_amd64.deb"

# Check the system package's dependencies and symlink without root access.
[[ $(dpkg-deb -f "$deb" Package) == blackpearl && $(dpkg-deb -f "$deb" Version) == "$version" ]]
[[ $(dpkg-deb -f "$deb" Replaces) == 'blackpearl-gpui (<= 0.3.194)' ]]
apt-get -s --no-install-recommends install "$deb" >"$work/apt.log" || { cat "$work/apt.log"; exit 1; }
dpkg-deb -x "$deb" "$work/debian"
desktop-file-validate "$work/debian/usr/share/applications/BlackPearl.desktop"
installed=$("$work/debian/usr/bin/blackpearl" --check-install)
[[ $installed == "$label" ]]

# Check a fresh install and replacement of an earlier program folder. Only
# app files should change. Leave the user's data and a parallel preview alone.
app="$HOME/.local/opt/BlackPearl"
mkdir -p "$app-GPUI" "$XDG_DATA_HOME/BlackPearl"
touch "$app-GPUI/keep" "$XDG_DATA_HOME/BlackPearl/keep"
bash "$installer" --no-launch
desktop-file-validate "$XDG_DATA_HOME/applications/BlackPearl.desktop"
touch "$app/obsolete"
bash "$installer" --no-launch
[[ $(cat "$app/.gpui-install") == "$version" && ! -e $app/obsolete ]]
[[ -f $app-GPUI/keep && -f $XDG_DATA_HOME/BlackPearl/keep ]]
diff -qr --exclude=.gpui-install "$app" "$work/debian/usr/lib/blackpearl"
installed=$("$app/blackpearl" --check-install)
[[ $installed == "$label" ]]
"$app/whisper-cli" --help >/dev/null 2>&1
tesseract --tessdata-dir "$app/Models/tessdata" --list-langs >"$work/models"
while read -r _ model; do grep -Fxq "${model%.traineddata}" "$work/models"; done <scripts/gpui-tessdata.sha256
# These libraries load on demand. A successful app launch alone misses
# broken dependencies or a mismatched native export.
python3 - "$app" <<'CHECK'
from ctypes import CDLL
from pathlib import Path
import sys

for lib, export in (
    ("cld3", "create_cld3"),
    ("onnxruntime", "OrtGetApiBase"),
    ("webrtc-apm", "webrtc_apm_create"),
    ("rnnoise", "rnnoise_create"),
    ("deepfilter", "wr_df_create"),
):
    getattr(CDLL(str(Path(sys.argv[1]) / f"lib{lib}.so")), export)
CHECK
mv -- "$installer" "$deb" "$out/"
echo "Verified both Linux installers for BlackPearl $version."
