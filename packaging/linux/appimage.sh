#!/bin/bash
# Builds Drift's AppImage: packaging/linux/appimage.sh OUT.AppImage
# It runs on systems as new as the one it's built on (glibc), so build it on the oldest with GTK 4.16: Debian 13, which
# podman brings. Needs podman, a Rust toolchain from rustup with the x86_64-unknown-linux-musl target, and curl.
set -euo pipefail
OUT=$(realpath -m "${1:?where to put the .AppImage}")
cd "$(dirname "$0")/../.."
ROOT=$PWD ID=io.github.dan_el_7.Drift WORK=$PWD/target/appimage
CARGO_HOME=${CARGO_HOME:-$HOME/.cargo} RUSTUP_HOME=${RUSTUP_HOME:-$HOME/.rustup}
DIR=$WORK/Drift.AppDir
rm -rf "$DIR"
mkdir -p "$DIR/usr/"{bin,lib,share} "$WORK/build" "$(dirname "$OUT")"

packaging/linux/helper/build.sh # the Direct helper travels with the app, as in the Flatpak
# Debian's GTK 4.18 takes whatever version of linux-dmabuf the compositor has, and crashes at startup on version 6
# (niri 26.12). So it's rebuilt to stop at 5, as GTK 4.20 does. That takes a while, but only the first time.
podman build -q -t drift-appimage - <<'F'
FROM docker.io/library/debian:13
RUN apt-get update -qq && apt-get install -y -qq --no-install-recommends build-essential pkg-config libgtk-4-dev libadwaita-1-dev patchelf squashfs-tools libglib2.0-bin >/dev/null
RUN set -e; sed -i 's/^Types: deb$/Types: deb deb-src/' /etc/apt/sources.list.d/debian.sources; \
  export DEB_BUILD_PROFILES="nocheck nodoc noudeb" DEB_BUILD_OPTIONS="nocheck nodoc noddebs"; \
  apt-get update -qq; apt-get build-dep -y -qq --no-install-recommends gtk4 >/dev/null; \
  mkdir /gtk; cd /gtk; apt-get source -qq gtk4; cd gtk4-*/; \
  sed -i 's/&zwp_linux_dmabuf_v1_interface, version)/\&zwp_linux_dmabuf_v1_interface, MIN (version, 5))/' gdk/wayland/gdkdisplay-wayland.c; \
  grep -q 'zwp_linux_dmabuf_v1_interface, MIN (version, 5))' gdk/wayland/gdkdisplay-wayland.c; \
  dpkg-buildpackage -b -uc -us >/gtk/log 2>&1 || { tail -50 /gtk/log; exit 1; }; \
  dpkg -i /gtk/libgtk-4-1_*.deb; cd /; rm -rf /gtk
F
# The program itself plus the libraries every desktop doesn't have. Left to the system: glibc, and what talks to its
# graphics drivers, display server and fonts (theirs have to match the driver's, not ours).
podman run -i --rm -v "$ROOT:/src" -v "$CARGO_HOME:/cargo" -v "$RUSTUP_HOME:/rustup:ro" -w /src -e CARGO_HOME=/cargo -e RUSTUP_HOME=/rustup drift-appimage bash -euo pipefail <<'F'
TOOLCHAIN=$(ls -d /rustup/toolchains/*-x86_64-unknown-linux-gnu | sort -V | tail -1)
export PATH=$TOOLCHAIN/bin:$PATH CARGO_TARGET_DIR=target/appimage/build CFLAGS="-ffile-prefix-map=/src=."
CARGO_ENCODED_RUSTFLAGS="--cfg"$'\x1f'"aes_armv8"$'\x1f'"--remap-path-prefix=/cargo=~"$'\x1f'"--remap-path-prefix=/src=." cargo build --release --locked -p drift-linux
D=target/appimage/Drift.AppDir/usr
install -m755 target/appimage/build/release/drift-gtk $D/bin/
strip $D/bin/drift-gtk
SYSTEM='^(ld-linux.*|lib(c|m|dl|rt|pthread|resolv|util|anl|GL|GLX|GLdispatch|OpenGL|EGL|gbm|drm|X11|X11-xcb|xcb|Xau|Xdmcp|wayland-client|fontconfig|freetype|expat|z|stdc\+\+|gcc_s))\.so'
ldd $D/bin/drift-gtk | awk '$2 == "=>" { print $1, $3 }' | while read -r name path; do
  [[ $name =~ $SYSTEM ]] || install -m644 "$path" "$D/lib/$name"
done
patchelf --set-rpath '$ORIGIN/../lib' $D/bin/drift-gtk
for l in $D/lib/*; do strip --strip-unneeded "$l"; patchelf --set-rpath '$ORIGIN' "$l"; done
mkdir -p $D/share/glib-2.0/schemas
cp /usr/share/glib-2.0/schemas/org.gtk.gtk4.*.xml $D/share/glib-2.0/schemas/
glib-compile-schemas $D/share/glib-2.0/schemas
rm $D/share/glib-2.0/schemas/*.xml
mkdir -p $D/share/licenses
for l in $D/lib/*; do # each library's licence, as its package gives it
  p=$(dpkg -S "$(readlink -f "$(ldconfig -p | awk -v n="$(basename "$l")" '$1 == n { print $NF; exit }')")" 2>/dev/null | head -1 | cut -d: -f1 || true)
  if [ -n "$p" ] && [ -e "/usr/share/doc/$p/copyright" ]; then cp -n "/usr/share/doc/$p/copyright" "$D/share/licenses/$p"; fi
done
F
cp packaging/linux/$ID.desktop packaging/linux/$ID.svg "$DIR/"
ln -s $ID.svg "$DIR/.DirIcon"
install -Dm644 packaging/linux/$ID.desktop -t "$DIR/usr/share/applications"
install -Dm644 packaging/linux/$ID.metainfo.xml "$DIR/usr/share/metainfo/$ID.appdata.xml"
install -Dm644 packaging/linux/$ID.svg -t "$DIR/usr/share/icons/hicolor/scalable/apps"
install -Dm644 packaging/linux/$ID-symbolic.svg -t "$DIR/usr/share/icons/hicolor/symbolic/apps"
install -Dm644 LICENSE NOTICE ui/windows/Assets/Fonts/OFL.txt -t "$DIR/usr/share/licenses/$ID"
install -Dm755 target/helper/x86_64-unknown-linux-musl/release/drift-direct packaging/linux/helper/setup.sh -t "$DIR/usr/share/drift-direct"
install -m644 packaging/linux/helper/*.conf packaging/linux/helper/*.service packaging/linux/helper/*.policy -t "$DIR/usr/share/drift-direct"
cat > "$DIR/AppRun" <<'F'
#!/bin/sh
# our GTK's settings descriptions and icons first, then the system's
D=$(dirname "$(readlink -f "$0")")
export APPDIR="${APPDIR:-$D}" XDG_DATA_DIRS="$D/usr/share:${XDG_DATA_DIRS:-/usr/local/share:/usr/share}"
exec "$D/usr/bin/drift-gtk" "$@"
F
chmod 755 "$DIR/AppRun"
if grep -rlaF "$HOME" "$DIR"; then echo "this machine's paths are in the files above" >&2; exit 1; fi

# An AppImage is a small program that mounts what follows it: https://github.com/AppImage/type2-runtime
RUNTIME=$WORK/runtime-x86_64
[ -s "$RUNTIME" ] || curl -fsSL -o "$RUNTIME" https://github.com/AppImage/type2-runtime/releases/download/continuous/runtime-x86_64
podman run --rm -v "$WORK:/w" drift-appimage mksquashfs /w/Drift.AppDir /w/image -root-owned -noappend -comp zstd -Xcompression-level 19 -quiet -no-progress
cat "$RUNTIME" "$WORK/image" > "$OUT"
chmod 755 "$OUT"
ls -lh "$OUT"
