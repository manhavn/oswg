#!/bin/sh
set -eu
cd "$(dirname "$0")/.."
test "$(id -u)" = 0
if [ ! -x /usr/local/share/mise/shims/oswg ] && [ ! -x /usr/local/bin/oswg ]; then
    echo 'Install oswg via mise --system or at /usr/local/bin/oswg first.' >&2
    exit 1
fi
test -f /etc/oswg/gateway.toml
test -f /etc/hostapd/hostapd.conf
printf '%s\n' 'u oswg - "OSWG web service" /var/lib/oswg /usr/sbin/nologin' | systemd-sysusers -
if [ ! -e /etc/oswg/admin.token ]; then
    (umask 077; openssl rand -hex 32 > /etc/oswg/admin.token)
fi
chown root:oswg /etc/oswg/admin.token
chmod 0640 /etc/oswg/admin.token
install -m 0644 systemd/oswg-manage.socket systemd/oswg-manage@.service /etc/systemd/system/
install -Dm 0644 web/update.py /usr/local/libexec/oswg-update.py
install -m 0644 systemd/oswg-update.socket systemd/oswg-update@.service /etc/systemd/system/
install -Dm 0644 web/management.conf /etc/systemd/system/oswg.service.d/management.conf
systemctl daemon-reload
systemctl enable --now oswg-manage.socket oswg-update.socket
systemctl restart oswg.service
