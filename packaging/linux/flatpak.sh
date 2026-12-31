#!/bin/bash
# Builds Drift's Flatpak: packaging/linux/flatpak.sh OUT.flatpak
# Needs flatpak, the GNOME runtime and SDK (flatpak install flathub org.gnome.{Platform,Sdk}//51) and a Rust
# toolchain from rustup, which is lent to the SDK's sandbox: the app has to be built against the runtime's libraries.
set -euo pipefail
OUT=$(realpath -m "${1:?where to put the .flatpak}")
cd "$(dirname "$0")/../.."
ROOT=$PWD ID=io.github.dan_el_7.Drift RUNTIME=51
RUST=${RUST_TOOLCHAIN:-$(ls -d "$HOME"/.rustup/toolchains/*-x86_64-unknown-linux-gnu | sort -V | tail -1)}
CARGO_HOME=${CARGO_HOME:-$HOME/.cargo}
WORK=$ROOT/target/flatpak
APP=$WORK/app
rm -rf "$APP" "$WORK/repo"
mkdir -p "$WORK/build" "$(dirname "$OUT")"

"$RUST/bin/cargo" fetch --locked
flatpak build-init "$APP" $ID org.gnome.Sdk org.gnome.Platform $RUNTIME
run() {
  flatpak build --filesystem="$ROOT" --filesystem="$RUST:ro" --filesystem="$CARGO_HOME" --env=CARGO_HOME="$CARGO_HOME" "$APP" "$@"
}
# Rust embeds source paths: map this machine's folders away, as the Windows and Android builds do.
export FLAGS="--cfg"$'\x1f'"aes_armv8"$'\x1f'"--remap-path-prefix=$CARGO_HOME=~"$'\x1f'"--remap-path-prefix=$ROOT=."$'\x1f'"--remap-path-prefix=$RUST=rust"$'\x1f'"--remap-path-prefix=$HOME=~"
run env PATH="$RUST/bin:/usr/bin" CARGO_TARGET_DIR="$WORK/build" CARGO_ENCODED_RUSTFLAGS="$FLAGS" \
  CFLAGS="-ffile-prefix-map=$HOME=~" cargo build --release --locked --offline -p drift-linux

cd packaging/linux
install -Dm755 "$WORK/build/release/drift-gtk" "$APP/files/bin/drift-gtk"
strip "$APP/files/bin/drift-gtk"
install -Dm644 $ID.desktop -t "$APP/files/share/applications"
install -Dm644 $ID.metainfo.xml -t "$APP/files/share/metainfo"
install -Dm644 $ID.svg -t "$APP/files/share/icons/hicolor/scalable/apps"
install -Dm644 $ID-symbolic.svg -t "$APP/files/share/icons/hicolor/symbolic/apps"
install -Dm644 "$ROOT/LICENSE" "$ROOT/NOTICE" "$ROOT/ui/windows/Assets/Fonts/OFL.txt" -t "$APP/files/share/licenses/$ID"
# the Direct helper travels with the app, which installs it on a click (desktop.rs, helper_setup)
HELPER=$ROOT/target/helper/x86_64-unknown-linux-musl/release/drift-direct
helper/build.sh
install -Dm755 "$HELPER" helper/setup.sh -t "$APP/files/share/drift-direct"
install -m644 helper/*.conf helper/*.service helper/*.policy -t "$APP/files/share/drift-direct"
# the listing software centres show
run appstreamcli compose --prefix=/ --origin=flatpak --result-root=/app --data-dir=/app/share/app-info/xmls --icons-dir=/app/share/app-info/icons/flatpak --components=$ID /app >/dev/null || run appstreamcli compose --help | head -40
if grep -rlaF "$HOME" "$APP/files"; then echo "this machine's paths are in the files above" >&2; exit 1; fi

# Bluetooth: BlueZ for finding phones, kernel sockets for talking to them.
# Drift.Direct is the optional Wi-Fi Direct helper (helper/): without it, nothing answers.
# org.freedesktop.Flatpak: to run that helper's setup outside the sandbox (pkexec asks for the password). This opens
# the sandbox, and Flathub wouldn't take it: to submit there, drop it and go back to the command to copy.
flatpak build-finish "$APP" --command=drift-gtk \
  --share=network --share=ipc --socket=wayland --socket=fallback-x11 --device=dri \
  --allow=bluetooth --system-talk-name=org.bluez \
  --system-talk-name=$ID.Direct --talk-name=org.freedesktop.Flatpak \
  --filesystem=xdg-download
flatpak build-export "$WORK/repo" "$APP" stable
flatpak build-bundle --runtime-repo=https://dl.flathub.org/repo/flathub.flatpakrepo "$WORK/repo" "$OUT" $ID stable
ls -lh "$OUT"
