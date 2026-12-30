#!/bin/sh
# Drift's Wi-Fi Direct helper, as root: `setup.sh install` or `setup.sh remove`. install.sh runs it.
# The helper joins the direct Wi-Fi link a phone opens for a transfer, and leaves it afterwards; only root may do
# that. Nothing is touched outside /usr/local and /etc (polkit before 124 only reads /usr/share).
set -eu
[ "$(id -u)" = 0 ] || { echo "this part needs root" >&2; exit 1; }
N=io.github.dan_el_7.Drift
BIN=/usr/local/libexec/drift-direct
SELF=/usr/local/libexec/drift-direct-setup
BUS=/etc/dbus-1/system.d/$N.Direct.conf
ACT=/usr/local/share/dbus-1/system-services/$N.Direct.service
UNIT=/etc/systemd/system/drift-direct.service
POL_LOCAL=/usr/local/share/polkit-1/actions/$N.policy
POL_USR=/usr/share/polkit-1/actions/$N.policy
systemd() { [ -d /run/systemd/system ]; }

if systemd; then systemctl stop drift-direct.service 2>/dev/null || true; fi
case "${1:-}" in
  remove)
    rm -f "$BIN" "$SELF" "$BUS" "$ACT" "$UNIT" "$POL_LOCAL"
    if [ -e "$POL_USR" ]; then rm -f "$POL_USR"; fi
    ;;
  install)
    cd "$(dirname "$0")"
    umask 022
    mkdir -p /usr/local/libexec /usr/local/share/dbus-1/system-services /etc/dbus-1/system.d
    install -m755 drift-direct "$BIN"
    install -m755 setup.sh "$SELF"
    install -m644 "$N.Direct.conf" "$BUS"
    sed "s|@BIN@|$BIN|" "$N.Direct.service" > "$ACT"
    if systemd; then sed "s|@BIN@|$BIN|" drift-direct.service > "$UNIT"; else sed -i '/^SystemdService=/d' "$ACT"; fi
    POL=$POL_USR
    for p in /usr/lib/polkit-1/polkitd /usr/libexec/polkitd /usr/libexec/polkit-1/polkitd; do
      if [ -r "$p" ] && grep -aq /usr/local/share/polkit-1/actions "$p"; then POL=$POL_LOCAL; fi
    done
    mkdir -p "$(dirname "$POL")"
    install -m644 "$N.policy" "$POL"
    if command -v restorecon >/dev/null; then restorecon "$BIN" "$SELF" "$BUS" "$ACT" "$POL" 2>/dev/null || true; fi
    if systemd && command -v restorecon >/dev/null; then restorecon "$UNIT" 2>/dev/null || true; fi
    ;;
  *) echo "setup.sh install | remove" >&2; exit 2 ;;
esac
if systemd; then systemctl daemon-reload; fi
# the bus and polkit look again
if command -v busctl >/dev/null; then
  busctl --system --quiet call org.freedesktop.DBus /org/freedesktop/DBus org.freedesktop.DBus ReloadConfig || true
elif command -v dbus-send >/dev/null; then
  dbus-send --system --type=method_call --dest=org.freedesktop.DBus / org.freedesktop.DBus.ReloadConfig || true
fi
if [ "$1" = install ] && systemd && command -v pkaction >/dev/null; then
  sleep 1
  pkaction --action-id "$N.direct" >/dev/null 2>&1 || systemctl try-restart polkit.service || true # it doesn't watch folders made after it started
fi
