#!/bin/bash
# Puts the app flatpak.sh built into a signed Flatpak repository, and writes the .flatpakref that installs from it:
#   repo.sh KEYDIR REPO-DIR URL OUTDIR
# REPO-DIR is what gets hosted at URL. Keep it between releases: it makes updates small.
set -euo pipefail
KEYS=$(realpath "$1") REPO=$(realpath -m "$2") URL=$3 OUT=$(realpath -m "$4")
cd "$(dirname "$0")/../.."
ID=io.github.dan_el_7.Drift APP=$PWD/target/flatpak/app
[ -d "$APP/export" ] || { echo "run packaging/linux/flatpak.sh first" >&2; exit 1; }
export GNUPGHOME; GNUPGHOME=$(mktemp -d)
trap 'gpgconf --kill all; rm -rf "$GNUPGHOME"' EXIT
gpg --batch --quiet --import "$KEYS/drift-flatpak.secret.asc"
FPR=$(gpg --list-secret-keys --with-colons | awk -F: '/^fpr/{print $10; exit}')
SIGN=(--gpg-sign="$FPR" --gpg-homedir="$GNUPGHOME")
mkdir -p "$REPO" "$OUT"
flatpak build-export "${SIGN[@]}" "$REPO" "$APP" stable
flatpak build-update-repo "${SIGN[@]}" --title=Drift --default-branch=stable --generate-static-deltas --prune --prune-depth=3 "$REPO"
touch "$REPO/.nojekyll" # GitHub Pages: serve it as it is
cat > "$OUT/drift.flatpakref" <<F
[Flatpak Ref]
Title=Drift
Name=$ID
Branch=stable
Url=$URL
SuggestRemoteName=drift
Homepage=https://github.com/dan-el-7/drift
IsRuntime=false
RuntimeRepo=https://dl.flathub.org/repo/flathub.flatpakrepo
GPGKey=$(base64 -w0 "$KEYS/drift-flatpak.pub.gpg")
F
du -sh "$REPO"
