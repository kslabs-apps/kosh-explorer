#!/bin/sh
# Makes the app icons from assets/kosh-explorer.svg (our own design) with macOS system tools only:
# desktop/mac/icon.icns + icon-dev.icns and desktop/windows/icon.ico + icon-dev.ico.
# The DEV variant is amber, not teal, so it is never mistaken for the released app.
# Run by hand on a Mac after the SVG changes; the results are committed.
#
#   scripts/make-icons.sh
set -eu
cd "$(dirname "$0")/.."
SVG=assets/kosh-explorer.svg
WORK=$(mktemp -d)
trap 'rm -rf "$WORK"' EXIT

make() { # <svg> <name>
  set -- "$1" "$2" "$WORK/$2.iconset"
  mkdir -p "$3"
  # Up to 512 px: a 1024 px frame would take the .icns past the suite's 250 KB icon limit.
  for n in 16 32 128 256 512; do
    sips -s format png -z "$n" "$n" "$1" --out "$3/icon_${n}x${n}.png" >/dev/null
    d=$((n * 2))
    [ "$d" -gt 512 ] || sips -s format png -z "$d" "$d" "$1" --out "$3/icon_${n}x${n}@2x.png" >/dev/null
  done
  iconutil -c icns "$3" -o "desktop/mac/$2.icns"
  # A Windows .ico whose images are PNG (Windows Vista and later read them).
  python3 - "$3" "desktop/windows/$2.ico" <<'PY'
import os, struct, sys
src, out = sys.argv[1], sys.argv[2]
sizes = [(16, "icon_16x16.png"), (32, "icon_32x32.png"), (64, "icon_32x32@2x.png"), (128, "icon_128x128.png"), (256, "icon_256x256.png")]
images = []
for n, name in sizes:
    with open(os.path.join(src, name), "rb") as f:
        images.append((n, f.read()))
head = struct.pack("<HHH", 0, 1, len(images))
offset = 6 + 16 * len(images)
table, data = b"", b""
for n, png in images:
    table += struct.pack("<BBBBHHII", n % 256, n % 256, 0, 0, 1, 32, len(png), offset + len(data))
    data += png
with open(out, "wb") as f:
    f.write(head + table + data)
PY
  echo "icon: desktop/mac/$2.icns, desktop/windows/$2.ico"
}

cp "$SVG" "$WORK/prod.svg"
# DEV: the teal tile becomes amber.
sed -e 's/#147d74/#cc6b0f/g' -e 's/#0b524c/#8c4005/g' -e 's/#083f3a/#6b3204/g' \
  -e 's/#042622/#3d1c02/g' -e 's/#042421/#3d1c02/g' -e 's/#7fe0d1/#ffd59a/g' "$SVG" > "$WORK/dev.svg"
mkdir -p desktop/mac desktop/windows
make "$WORK/prod.svg" icon
make "$WORK/dev.svg" icon-dev
