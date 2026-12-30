#!/bin/sh
# Installs or updates Drift for Linux: https://github.com/dan-el-7/drift
#
#   curl -fsSL https://driftshare.pages.dev/install.sh | sh
#   … | sh -s -- --no-direct     only the app, without the Wi-Fi Direct helper (no password needed)
#   … | sh -s -- --uninstall     takes both out again; --purge removes settings and trusted devices too
#
# The app is a Flatpak, installed for you only. The helper is a small system service that joins a phone's direct
# Wi-Fi link; it needs your password once.
set -eu

ID=io.github.dan_el_7.Drift
REMOTE=drift
FROM=${DRIFT_FROM:-https://driftshare.pages.dev} # DRIFT_FROM: to test
SETUP=/usr/local/libexec/drift-direct-setup

say() { printf '%s\n' "$*"; }
die() { printf 'drift: %s\n' "$*" >&2; exit 1; }
have() { command -v "$1" >/dev/null 2>&1; }

as_root() {
  if [ "$(id -u)" = 0 ]; then "$@"
  elif have sudo && (: </dev/tty) 2>/dev/null; then sudo "$@" </dev/tty
  elif have pkexec; then pkexec "$@"
  else die "this part needs sudo or pkexec"; fi
}

fetch() { curl -fsSL --retry 3 -o "$2" "$FROM/$1" || die "couldn't download $1"; }

get_flatpak() {
  have flatpak && return
  say "Drift needs Flatpak. Installing it from your distribution:"
  if have apt-get; then as_root apt-get install -y flatpak
  elif have dnf; then as_root dnf install -y flatpak
  elif have pacman; then as_root pacman -S --needed --noconfirm flatpak
  elif have zypper; then as_root zypper --non-interactive install flatpak
  else die "install Flatpak first: https://flatpak.org/setup"; fi
  have flatpak || die "Flatpak didn't install"
}

# what's installed for this user: "id/arch/branch origin", one per line
installed() { flatpak list --user --app --columns=ref,origin 2>/dev/null | awk -v id="$ID/" 'index($1, id) == 1 { print $1, $2 }'; }

remove_app() {
  installed | while read -r ref _; do flatpak uninstall --user -y --noninteractive "$@" "$ref" </dev/null; done
}

install_app() {
  get_flatpak
  fetch drift.flatpakref "$TMP/drift.flatpakref"
  url=$(sed -n 's/^Url=//p' "$TMP/drift.flatpakref")
  known=$(flatpak remotes --user --show-disabled --columns=name,url 2>/dev/null | awk -v r=$REMOTE '$1 == r { print $2 }')
  if [ -n "$known" ] && [ "${known%/}" != "${url%/}" ]; then # the repository moved
    remove_app
    flatpak remote-delete --user --force $REMOTE
  fi
  if [ "$(installed)" = "$ID/$ARCH/stable $REMOTE" ]; then
    say "Updating Drift"
    flatpak update --user -y --noninteractive $ID
  else
    # one from a downloaded file never updates: replace it (its settings stay)
    remove_app
    say "Installing Drift (the first time also gets the GNOME runtime, about 400 MB, if you don't have it)"
    flatpak remote-add --user --if-not-exists flathub https://dl.flathub.org/repo/flathub.flatpakrepo
    flatpak install --user -y --noninteractive "$TMP/drift.flatpakref"
  fi
}

install_helper() {
  F=drift-direct-linux-$ARCH.tar.gz
  fetch "$F" "$TMP/$F"
  fetch "$F.sha256" "$TMP/$F.sha256"
  (cd "$TMP" && sha256sum -c --quiet "$F.sha256") || die "the helper's checksum doesn't match, so it wasn't installed"
  tar -xzf "$TMP/$F" -C "$TMP"
  if cmp -s "$TMP/drift-direct/drift-direct" /usr/local/libexec/drift-direct && cmp -s "$TMP/drift-direct/setup.sh" $SETUP; then
    say "The Wi-Fi Direct helper is up to date"
    D=$ID.Direct
    if have busctl && busctl --system call $D /io/github/dan_el_7/Drift/Direct "${D}1" Firewall 2>/dev/null | grep -q blocked; then
      say "Your firewall hides phones: letting in what Drift needs (asks for your password)"
      as_root sh $SETUP open
    fi
    return
  fi
  say "Installing the Wi-Fi Direct helper (asks for your password). If a firewall hides phones, it lets in what Drift needs."
  if as_root sh "$TMP/drift-direct/setup.sh" install; then return; fi
  say "The helper wasn't installed. Drift works without it, over your Wi-Fi or Bluetooth."
}

uninstall() {
  if have flatpak; then
    flatpak kill $ID 2>/dev/null || true
    if [ "$PURGE" = 1 ]; then remove_app --delete-data; rm -rf "$HOME/.var/app/$ID"; else remove_app; fi
    flatpak remote-delete --user --force $REMOTE 2>/dev/null || true
  fi
  rm -f "${XDG_CONFIG_HOME:-$HOME/.config}/autostart/$ID.desktop"
  if [ -e $SETUP ]; then
    say "Removing the Wi-Fi Direct helper (asks for your password)"
    as_root sh $SETUP remove
  fi
  if [ "$PURGE" = 1 ]; then say "Drift is gone, settings and all."; else say "Drift is gone. Its settings are still in ~/.var/app/$ID (--purge removes them)."; fi
}

# in a function, so a download cut short runs nothing
main() {
  DIRECT=1 PURGE=0 REMOVE=0
  for a in "$@"; do
    case $a in
      --no-direct) DIRECT=0 ;;
      --uninstall) REMOVE=1 ;;
      --purge) PURGE=1 ;;
      *) die "unknown option $a (--no-direct, --uninstall, --purge)" ;;
    esac
  done
  [ "$(uname -s)" = Linux ] || die "this is for Linux"
  [ "$(id -u)" != 0 ] || die "run it as yourself, not as root: it asks when it needs to"
  if [ $REMOVE = 1 ]; then uninstall; return; fi
  [ $PURGE = 0 ] || die "--purge goes with --uninstall"
  have curl || die "it needs curl"
  ARCH=$(uname -m)
  [ "$ARCH" = x86_64 ] || die "there's no build for $ARCH yet"
  TMP=$(mktemp -d)
  trap 'rm -rf "$TMP"' EXIT
  install_app
  [ $DIRECT = 0 ] || install_helper
  say "Done. Drift is in your apps, or: flatpak run $ID"
}
main "$@"
