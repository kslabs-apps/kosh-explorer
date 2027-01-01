#!/bin/sh
# Makes the macOS app from the built program (target/release/kosh), with its icon and its version
# from Cargo.toml. Not signed yet: scripts/mac/sign-app.sh does that.
#
#   desktop/mac/make-app.sh prod|dev <folder for the .app>
set -eu
VARIANT=${1:?prod or dev}
OUT=${2:?output folder}
cd "$(dirname "$0")/../.."
case "$VARIANT" in
  prod) NAME="Kosh Explorer"; ID=com.ks.koshexplorer; ICON=icon ;;
  dev) NAME="Kosh Explorer DEV"; ID=com.ks.koshexplorer.dev; ICON=icon-dev ;;
  *) echo "prod or dev, not $VARIANT" >&2; exit 2 ;;
esac
PROGRAM=target/release/kosh
[ -x "$PROGRAM" ] || { echo "$PROGRAM is not built: cargo build --release -p kosh-explorer" >&2; exit 1; }
file -b "$PROGRAM" | grep -q 'arm64' || { echo "$PROGRAM is not an Apple silicon (arm64) program" >&2; exit 1; }
VERSION=$(sed -n 's/^version = "\(.*\)"$/\1/p' Cargo.toml | head -1)
APP="$OUT/$NAME.app"
[ ! -e "$APP" ] || { echo "$APP is already there" >&2; exit 1; }
mkdir -p "$APP/Contents/MacOS" "$APP/Contents/Resources"
cp "$PROGRAM" "$APP/Contents/MacOS/kosh"
cp "desktop/mac/$ICON.icns" "$APP/Contents/Resources/icon.icns"
cp LICENSE "$APP/Contents/Resources/LICENSE.txt"
node scripts/licences.mjs notices macos > "$APP/Contents/Resources/THIRD-PARTY-LICENSES.txt"
sed "s/@NAME@/$NAME/; s/@ID@/$ID/; s/@VERSION@/$VERSION/" desktop/mac/Info.plist > "$APP/Contents/Info.plist"
plutil -lint -s "$APP/Contents/Info.plist"
echo "app: $APP ($VERSION)"
