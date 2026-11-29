#!/bin/sh
# Install or upgrade DebugShare from this folder. Run as root: sudo ./install.sh
set -e
cd "$(dirname "$0")"

if [ "$(id -u)" -ne 0 ]; then
    echo "Run as root: sudo ./install.sh" >&2
    exit 1
fi
if [ ! -d /run/systemd/system ]; then
    echo "systemd is required." >&2
    exit 1
fi

upgrade=0
[ -e /usr/local/bin/debugshare ] && upgrade=1

install -m755 debugshare /usr/local/bin/debugshare

if ! getent passwd debugshare >/dev/null; then
    useradd --system --user-group --no-create-home --home-dir /var/lib/debugshare \
        --shell /usr/sbin/nologin debugshare
fi

install -m644 debugshare.service /etc/systemd/system/debugshare.service
# Settings file: created once, never overwritten.
[ -e /etc/default/debugshare ] || install -m644 debugshare.default /etc/default/debugshare

systemctl daemon-reload
if [ "$upgrade" = 1 ]; then
    systemctl enable debugshare.service >/dev/null 2>&1
    systemctl restart debugshare.service
    echo "DebugShare upgraded to $(/usr/local/bin/debugshare --version) and restarted."
else
    systemctl enable --now debugshare.service
    echo
    echo "$(/usr/local/bin/debugshare --version) is running on port 8090 (plain HTTP)."
    echo "Put it behind an HTTPS reverse proxy or tunnel before exposing it."
    echo "Initial admin password:  sudo journalctl -u debugshare | grep password"
    echo "Settings:                /etc/default/debugshare"
    echo
fi
