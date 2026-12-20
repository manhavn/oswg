#!/bin/sh
set -eu
cd "$(dirname "$0")/.."
test "$(id -u)" = 0
if [ ! -x /usr/local/share/mise/shims/oswg ] && [ ! -x /usr/local/bin/oswg ]; then
    echo 'Install oswg via mise --system or at /usr/local/bin/oswg first.' >&2
    exit 1
fi
test -f /etc/oswg/gateway.toml
printf '%s\n' 'u oswg - "OSWG web service" /var/lib/oswg /usr/sbin/nologin' | systemd-sysusers -
if [ ! -e /etc/oswg/admin.token ]; then
    (umask 077; openssl rand -hex 32 > /etc/oswg/admin.token)
fi
chown root:oswg /etc/oswg/admin.token
chmod 0640 /etc/oswg/admin.token
install -m 0644 systemd/oswg-manage.socket systemd/oswg-manage@.service /etc/systemd/system/
install -m 0644 systemd/oswg-wifi.service systemd/oswg-wifi.timer systemd/oswg-radio@.service /etc/systemd/system/
install -Dm 0644 web/update.py /usr/local/libexec/oswg-update.py
install -m 0644 systemd/oswg-update.socket systemd/oswg-update@.service /etc/systemd/system/
install -m 0644 systemd/oswg-bt.socket systemd/oswg-bt@.service systemd/oswg-bt.service systemd/oswg-bt.timer /etc/systemd/system/
install -m 0644 udev/80-oswg-wifi.rules udev/81-oswg-bluetooth.rules udev/81-oswg-aic8800dc.rules /etc/udev/rules.d/
install -Dm 0644 web/management.conf /etc/systemd/system/oswg.service.d/management.conf
# OSWG now owns one hostapd instance per saved Wi-Fi module.
systemctl disable --now hostapd.service >/dev/null 2>&1 || true
find /etc/systemd/system -path '*.wants/hostapd.service' -type l -delete
rm -f /etc/systemd/system/hostapd.service.d/50-oswg.conf
rmdir /etc/systemd/system/hostapd.service.d 2>/dev/null || true
systemctl daemon-reload
udevadm control --reload-rules
systemctl enable --now oswg-manage.socket oswg-update.socket oswg-bt.socket oswg-bt.timer oswg-wifi.timer
systemctl start oswg-wifi.service oswg-bt.service
systemctl restart oswg.service
