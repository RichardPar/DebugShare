#!/bin/sh
# Remove DebugShare installed with install.sh. Data in /var/lib/debugshare and
# settings in /etc/default/debugshare are kept. Run as root: sudo ./uninstall.sh
set -e

if [ "$(id -u)" -ne 0 ]; then
    echo "Run as root: sudo ./uninstall.sh" >&2
    exit 1
fi

systemctl disable --now debugshare.service >/dev/null 2>&1 || true
rm -f /etc/systemd/system/debugshare.service /usr/local/bin/debugshare
systemctl daemon-reload

echo "DebugShare removed."
echo "Kept: /var/lib/debugshare (users, chats, files), /etc/default/debugshare and the 'debugshare' user."
echo "To delete those too:  sudo rm -rf /var/lib/debugshare /etc/default/debugshare && sudo userdel debugshare"
