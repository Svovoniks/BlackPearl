#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$0")/.."
exe=${1:-src/BlackPearl.Gpui/target/release/blackpearl}
media=${2:-}
out=${3:-artifacts}
version=$(sed -n 's|.*<Version>\([0-9.]*\)</Version>.*|\1|p' Directory.Build.props)
[[ $version =~ ^[0-9]+\.[0-9]+\.[0-9]+$ ]]
mkdir -p -- "$out"
work=$(mktemp -d "$out/.gpui-installer.XXXXXXXX")
trap 'rm -rf -- "$work"' EXIT
bash scripts/package-gpui-linux.sh "$exe" "$media" "$work/app.tar.gz"
digest=$(sha256sum "$work/app.tar.gz" | cut -d ' ' -f 1)
sed -e "s/@DIGEST@/$digest/g" -e "s/@VERSION@/$version/g" packaging/install-gpui-linux.sh > "$work/setup"
cat "$work/app.tar.gz" >> "$work/setup"
chmod 755 "$work/setup"
installer="$out/BlackPearl-GPUI-Setup-$version-linux-x64.run"
mv -- "$work/setup" "$installer"
sha256sum "$installer"
