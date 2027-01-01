#!/bin/sh
# Makes the Windows installer from the built programs (target\release\kosh.exe and its Recycle Bin
# helper kosh-shell.exe), with the version from Cargo.toml. Runs in Git Bash, with WiX 3 (on GitHub's
# Windows images; its folder is in the variable WIX).
#
#   desktop/windows/make-msi.sh prod|dev <output.msi>
set -eu
VARIANT=${1:?prod or dev}
OUT=${2:?output msi}
case "$VARIANT" in
  prod | dev) ;;
  *) echo "prod or dev, not $VARIANT" >&2; exit 2 ;;
esac
cd "$(dirname "$0")/../.."
for f in target/release/kosh.exe target/release/kosh-shell.exe; do
  [ -s "$f" ] || { echo "$f is not built: cargo build --release -p kosh-explorer -p kosh-shell" >&2; exit 1; }
done
VERSION=$(sed -n 's/^version = "\(.*\)"$/\1/p' Cargo.toml | head -1)
TOOLS="$(cygpath -u "${WIX:?WiX 3 is not installed}")/bin"
mkdir -p target/msi "$(dirname "$OUT")"
node scripts/licences.mjs notices windows > target/msi/notices.txt
"$TOOLS/candle.exe" -nologo -arch x64 "-dVariant=$VARIANT" "-dVersion=$VERSION" \
  -out 'target\msi\installer.wixobj' 'desktop\windows\installer.wxs'
"$TOOLS/light.exe" -nologo -spdb -out "$(cygpath -w "$OUT")" 'target\msi\installer.wixobj'
echo "msi: $OUT ($VERSION)"
