#!/bin/bash
# Builds the helper as one static file and packs it for install.sh: helper/build.sh OUTDIR
# Needs rustup's x86_64-unknown-linux-musl target.
set -euo pipefail
OUT=$(realpath -m "${1:?where to}")
cd "$(dirname "$0")/../../.."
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
ls -lh "$OUT/$NAME"
