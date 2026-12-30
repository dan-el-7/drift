#!/bin/bash
# Builds the helper as one static file and packs it for install.sh: helper/build.sh OUTDIR
# Needs rustup's x86_64-unknown-linux-musl target.
set -euo pipefail
OUT=$(realpath -m "${1:?where to}")
cd "$(dirname "$0")/../../.."
# People update the helper by hand, and Drift tells them to by its version: a changed helper needs a new one.
VERSION=$(sed -n 's/^const VERSION: u32 = \([0-9]*\);.*/\1/p' direct-helper/src/helper.rs)
LATEST=$(sed -n 's/^pub const LATEST: u32 = \([0-9]*\);.*/\1/p' platform-linux/src/direct.rs)
[ "$VERSION" = "$LATEST" ] || { echo "VERSION in direct-helper is $VERSION, LATEST in platform-linux/src/direct.rs is $LATEST: make them the same" >&2; exit 1; }
SUM=$(cat direct-helper/src/*.rs packaging/linux/helper/{setup.sh,*.conf,*.service,*.policy} | sha256sum | cut -c1-64)
SEEN=packaging/linux/helper/published # one line per version that went out: "version sum"
KNOWN=$(awk -v v="$VERSION" '$1 == v { print $2 }' $SEEN 2>/dev/null || true)
[ -z "$KNOWN" ] || [ "$KNOWN" = "$SUM" ] || { echo "the helper changed since version $VERSION went out: raise VERSION and LATEST" >&2; exit 1; }
T=x86_64-unknown-linux-musl NAME=drift-direct-linux-x86_64.tar.gz
CARGO_ENCODED_RUSTFLAGS="--remap-path-prefix=$PWD=."$'\x1f'"--remap-path-prefix=$HOME=~"$'\x1f'"-Cstrip=symbols" \
  PATH=$HOME/.cargo/bin:$PATH CARGO_TARGET_DIR=target/helper cargo build --release --locked -p drift-direct --target $T
BIN=target/helper/$T/release/drift-direct
if grep -aqF "$HOME" $BIN; then echo "this machine's paths are in $BIN" >&2; exit 1; fi
W=$(mktemp -d); trap 'rm -rf "$W"' EXIT
mkdir -p "$W/drift-direct" "$OUT"
install -m755 $BIN packaging/linux/helper/setup.sh "$W/drift-direct/"
install -m644 packaging/linux/helper/*.{conf,service,policy} LICENSE "$W/drift-direct/"
tar -C "$W" --owner=0 --group=0 --sort=name --mtime=@0 -cf - drift-direct | gzip -9n > "$OUT/$NAME"
(cd "$OUT" && sha256sum "$NAME" > "$NAME.sha256")
[ -n "$KNOWN" ] || echo "version $VERSION; once it's published, add to $SEEN: $VERSION $SUM"
ls -lh "$OUT/$NAME"
