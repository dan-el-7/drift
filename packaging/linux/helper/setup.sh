#!/bin/sh
# Drift's Wi-Fi Direct helper, as root: `setup.sh install` or `setup.sh remove`. install.sh runs it.
# `setup.sh open` looks at the firewall again (you turned one on later); `setup.sh close` undoes that.
# The helper joins the direct Wi-Fi link a phone opens for a transfer, and leaves it afterwards; only root may do
# that. Files go nowhere outside /usr/local and /etc (polkit before 124 only reads /usr/share).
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
FIREWALL=/etc/drift-direct.firewall # what we opened, to close just that again
systemd() { [ -d /run/systemd/system ]; }

# A firewall that refuses new connections hides phones (they answer a search by mDNS) and blocks the direct link
# (the phone connects to us: ports 47621-47625, only from the phone's own network). Only what's closed is opened.
LINK=192.168.49.0/24
RULE="rule family=ipv4 source address=$LINK port port=47621-47625 protocol=tcp accept"
note() { printf '%s\n' "$*" >> "$FIREWALL"; }
open_firewall() {
  if command -v firewall-cmd >/dev/null && firewall-cmd --state >/dev/null 2>&1; then
    zones=$(firewall-cmd --get-default-zone)
    for i in /sys/class/net/*/wireless; do # the zone the Wi-Fi is in, if it's another one
      if [ -e "$i" ]; then i=${i%/wireless}; zones="$zones $(firewall-cmd --get-zone-of-interface="${i##*/}" 2>/dev/null || true)"; fi
    done
    for z in $(printf '%s\n' $zones | sort -u); do
      [ "$(firewall-cmd --zone="$z" --get-target --permanent 2>/dev/null)" != ACCEPT ] || continue
      if ! firewall-cmd -q --zone="$z" --query-service=mdns && ! firewall-cmd -q --zone="$z" --query-port=5353/udp; then
        firewall-cmd -q --zone="$z" --add-service=mdns && firewall-cmd -q --permanent --zone="$z" --add-service=mdns && note "firewalld $z mdns"
      fi
      if ! firewall-cmd -q --zone="$z" --query-port=47621-47625/tcp && ! firewall-cmd -q --zone="$z" --query-rich-rule="$RULE"; then
        firewall-cmd -q --zone="$z" --add-rich-rule="$RULE" && firewall-cmd -q --permanent --zone="$z" --add-rich-rule="$RULE" && note "firewalld $z link"
      fi
    done
  elif command -v ufw >/dev/null && ufw status 2>/dev/null | grep -q "^Status: active"; then
    # ufw lets mDNS in by itself
    case $(ufw show added 2>/dev/null) in
      *47621:47625*) ;;
      *) ufw allow proto tcp from $LINK to any port 47621:47625 comment "Drift direct link" >/dev/null && note "ufw link" ;;
    esac
  fi
}
close_firewall() {
  [ -e "$FIREWALL" ] || return 0
  while read -r kind a b; do
    case "$kind $b" in
      "firewalld mdns") for p in "" --permanent; do firewall-cmd -q $p --zone="$a" --remove-service=mdns || true; done ;;
      "firewalld link") for p in "" --permanent; do firewall-cmd -q $p --zone="$a" --remove-rich-rule="$RULE" || true; done ;;
      "ufw ") ufw delete allow proto tcp from $LINK to any port 47621:47625 >/dev/null 2>&1 || true ;;
    esac
  done < "$FIREWALL"
  rm -f "$FIREWALL"
}

case "${1:-}" in
  open) open_firewall; exit ;;
  close) close_firewall; exit ;;
esac
if systemd; then systemctl stop drift-direct.service 2>/dev/null || true; fi
case "${1:-}" in
  remove)
    close_firewall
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
    open_firewall || echo "couldn't look at the firewall; if phones can't find this PC, let mDNS in" >&2
    ;;
  *) echo "setup.sh install | remove | open | close" >&2; exit 2 ;;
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
