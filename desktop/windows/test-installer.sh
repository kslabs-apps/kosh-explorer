#!/bin/sh
# Installs the installer without questions (this user only, no administrator), looks at what it made,
# uninstalls, and checks that it is gone. Runs in Git Bash, on a CI computer only.
#
#   desktop/windows/test-installer.sh <file.msi> "Kosh Explorer" | "Kosh Explorer DEV"
set -eu
# With its full path: the folder changes below, and msiexec has its own idea of the current one.
MSI=$(cygpath -aw "${1:?installer}")
NAME=${2:?product name}
cd "$(dirname "$0")/../.."
[ "${CI:-}" = true ] || { echo "only on a CI computer: this installs and removes $NAME" >&2; exit 2; }
case "$NAME" in *DEV) ID=com.ks.koshexplorer.dev ;; *) ID=com.ks.koshexplorer ;; esac
DIR="$(cygpath -u "$LOCALAPPDATA")/$NAME"
LINK="$(cygpath -u "$APPDATA")/Microsoft/Windows/Start Menu/Programs/$NAME.lnk"
LOG="$RUNNER_TEMP/kosh-explorer-msi.log"
msi() {
  MSYS2_ARG_CONV_EXCL="*" msiexec "$1" "$MSI" /qn /norestart "/l*v" "$(cygpath -w "$LOG")" ||
    { echo "::error::msiexec $1 ended with $? (the last 8 bits; the log has the whole number)"; iconv -f UTF-16LE -t UTF-8 "$LOG" | tail -60; exit 1; }
}
mark() { MSYS2_ARG_CONV_EXCL="*" reg query "HKCU\\Software\\KS Labs\\$ID" /v installed; }
msi /i
for f in "$DIR/$NAME.exe" "$DIR/kosh-shell.exe" "$DIR/LICENSE.txt" "$DIR/THIRD-PARTY-LICENSES.txt" "$LINK"; do
  [ -s "$f" ] || { echo "::error::not installed: $f"; exit 1; }
done
mark >/dev/null || { echo "::error::the install mark is missing"; exit 1; }
echo "installed: $DIR"
msi /x
for f in "$DIR" "$LINK"; do
  [ ! -e "$f" ] || { echo "::error::left behind: $f"; exit 1; }
done
! mark >/dev/null 2>&1 || { echo "::error::the install mark is left behind"; exit 1; }
echo "uninstalled"
