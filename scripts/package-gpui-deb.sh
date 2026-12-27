#!/usr/bin/env bash
# Build the same Linux payload for APT, without installing or starting the app.
set -euo pipefail
cd "$(dirname "$0")/.."
umask 022
exe=${1:-src/BlackPearl.Gpui/target/release/blackpearl}
media=${2:-}
out=${3:-artifacts}
version=$(sed -n 's|.*<Version>\([0-9.]*\)</Version>.*|\1|p' Directory.Build.props)
[[ $version =~ ^[0-9]+\.[0-9]+\.[0-9]+$ ]]
mkdir -p -- "$out"
work=$(mktemp -d "$out/.gpui-deb.XXXXXXXX")
trap 'rm -rf -- "$work"' EXIT
if [[ $exe == --stable-payload ]]; then
    payload=$media
    name=blackpearl
    product=BlackPearl
    title=BlackPearl
    description='BlackPearl desktop media player and watch rooms'
else
    payload="$work/app.tar.gz"
    name=blackpearl-gpui
    product=BlackPearl-GPUI
    title='BlackPearl GPUI'
    description='BlackPearl desktop media player and watch rooms (GPUI preview)'
    bash scripts/package-gpui-linux.sh "$exe" "$media" "$payload"
fi
root="$work/package"
app="$root/usr/lib/$name"
mkdir -p "$app" "$root/usr/bin" "$root/usr/share/applications" "$root/DEBIAN"
tar -xzf "$payload" -C "$app" --no-same-owner

# Some prepared models and shared libraries are owner-only. APT installs
# them as root and every user who runs the player needs to read them.
find "$app" -type d -exec chmod 755 {} +
find "$app" -type f -exec chmod 644 {} +
chmod 755 "$app/blackpearl"
if [[ -f $app/whisper-cli ]]; then chmod 755 "$app/whisper-cli"; fi
ln -s "../lib/$name/blackpearl" "$root/usr/bin/$name"
install -Dm644 "$app/BlackPearl.png" "$root/usr/share/icons/hicolor/256x256/apps/$name.png"
install -Dm644 packaging/BlackPearl-Linux-NOTICES.md "$root/usr/share/doc/$name/THIRD-PARTY-NOTICES.md"
desktop="$root/usr/share/applications/$product.desktop"
cat >"$desktop" <<EOF
[Desktop Entry]
Type=Application
Name=$title
Exec=$name %f
Icon=$name
Terminal=false
Categories=AudioVideo;Player;Video;
MimeType=video/mp4;video/x-matroska;video/x-msvideo;video/x-ms-wmv;video/mpeg;video/quicktime;video/webm;video/ogg;audio/mpeg;audio/flac;audio/ogg;audio/wav;
EOF
if command -v desktop-file-validate >/dev/null; then desktop-file-validate "$desktop"; fi

read -r minimum < "$app/minimum-glibc.txt"
cat >"$root/DEBIAN/control" <<EOF
Package: $name
Version: $version
Architecture: amd64
Section: video
Priority: optional
Maintainer: BlackPearl <Svovoniks@users.noreply.github.com>
Homepage: https://github.com/Svovoniks/BlackPearl
Installed-Size: $(du -sk "$root/usr" | cut -f1)
Depends: libc6 (>= $minimum), libasound2t64 | libasound2, libgcc-s1, libstdc++6, libopus0, libxcb1, libxkbcommon0, libxkbcommon-x11-0, libwayland-client0, libx11-6, libvulkan1, libmpv2, ffmpeg, fonts-noto-core, tesseract-ocr
Recommends: libnotify-bin, xdg-utils, xdg-user-dirs
Description: $description
 Browse a local media library, play movies and episodes, manage queues
 and watch together in synchronized rooms.
EOF
package="${name}_${version}_amd64.deb"
# The first local preview used BlackPearl.desktop too. Permit APT to transfer
# ownership of only that overlapping file, leaving the separate preview intact.
if [[ $name == blackpearl ]]; then
    echo 'Replaces: blackpearl-gpui (<= 0.3.194)' >> "$root/DEBIAN/control"
fi
dpkg-deb --root-owner-group -Zxz -z3 --build "$root" "$work/$package"
mv -- "$work/$package" "$out/$package"
sha256sum "$out/$package"
