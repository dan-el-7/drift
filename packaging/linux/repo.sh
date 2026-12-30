#!/bin/bash
# Puts the app flatpak.sh built into a signed Flatpak repository, and writes the .flatpakref that installs from it:
#   repo.sh KEYDIR SITE-DIR https://driftshare.pages.dev OUTDIR
# SITE-DIR is the whole website (Cloudflare Pages), with the repository in repo/. Keep it between releases: it holds
# the last versions. The address is in every installed copy: change it only with a redirect from the old one.
set -euo pipefail
KEYS=$(realpath "$1") SITE=$(realpath -m "$2") URL=${3%/}/repo OUT=$(realpath -m "$4")
cd "$(dirname "$0")/../.."
REPO=$SITE/repo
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
# Without a 404 page, Pages answers a missing file with the home page, and Flatpak would take that for data.
cat > "$SITE/404.html" <<F
<!doctype html><meta charset="utf-8"><title>Not here</title><p>Not here. Drift is at <a href="https://github.com/dan-el-7/drift">github.com/dan-el-7/drift</a>.
F
cat > "$SITE/index.html" <<F
<!doctype html><meta charset="utf-8"><title>Drift</title><p>Drift's Flatpak repository. Get Drift at <a href="https://github.com/dan-el-7/drift">github.com/dan-el-7/drift</a>.
F
# objects never change under their name; what lists them has to be fresh
cat > "$SITE/_headers" <<F
/repo/objects/*
  Cache-Control: public, max-age=31536000, immutable
/repo/deltas/*
  Cache-Control: public, max-age=31536000, immutable
/repo/summary*
  Cache-Control: no-cache
/repo/refs/*
  Cache-Control: no-cache
/install.sh
  Cache-Control: no-cache
  Content-Type: text/plain; charset=utf-8
/drift*
  Cache-Control: no-cache
F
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
# what install.sh fetches: itself, the ref, and the helper from helper/build.sh OUTDIR
cp packaging/linux/install.sh "$OUT/drift.flatpakref" "$OUT"/drift-direct-linux-*.tar.gz "$OUT"/drift-direct-linux-*.tar.gz.sha256 "$SITE/"
du -sh "$SITE"
echo "$(find "$SITE" -type f | wc -l) files, the largest $(find "$SITE" -type f -printf '%s\n' | sort -n | tail -1) bytes (Pages: 20,000 files, 25 MiB each)"
