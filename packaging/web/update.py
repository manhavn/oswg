"""One authenticated dashboard transaction per systemd socket connection."""
import fcntl
import hashlib
import io
import json
import os
import platform
import re
import socket
import subprocess
import tarfile
import time
import tomllib
import traceback
import urllib.request
from pathlib import Path

REPO = 'manhavn/oswg'
TOOL = 'github:' + REPO
CONFIG = Path('/etc/mise/config.toml')
STATE = Path('/run/oswg-update')
MISE = '/usr/local/bin/mise'
HEALTH = 'http://127.0.0.1:8080/api/v1/health'


def version(text):
    if not re.fullmatch(r'(?:0|[1-9][0-9]*)\.(?:0|[1-9][0-9]*)\.(?:0|[1-9][0-9]*)', text):
        raise ValueError('Not a stable version')
    return tuple(map(int, text.split('.')))


def download(url, limit, timeout=12):
    with urllib.request.urlopen(url, timeout=timeout) as response:
        data = response.read(limit + 1)
        if len(data) > limit:
            raise ValueError('Response too large')
        return data


def current():
    return json.loads(download(HEALTH, 4096, 2))['version']


def latest():
    release = json.loads(download(f'https://api.github.com/repos/{REPO}/releases/latest', 524288))
    tag = release['tag_name']
    if not tag.startswith('v') or release['prerelease'] or release['draft']:
        raise ValueError('Not a stable release')
    version(tag[1:])
    libc = 'gnu' if platform.libc_ver()[0] == 'glibc' else 'musl'
    name = f'oswg-{tag}-{platform.machine()}-unknown-linux-{libc}.tar.gz'
    asset = next(a for a in release['assets'] if a['name'] == name)
    return tag[1:], name, asset['digest']


def run(*args, timeout=15):
    return subprocess.run(args, check=True, timeout=timeout, stdout=subprocess.PIPE,
                          text=True, stdin=subprocess.DEVNULL).stdout.strip()


def activate(config, expected):
    tmp = CONFIG.with_name('.oswg-config.tmp')
    tmp.write_bytes(config)
    tmp.chmod(CONFIG.stat().st_mode & 0o777)
    tmp.replace(CONFIG)
    run(MISE, 'reshim', '--system')
    run('systemctl', 'restart', 'oswg.service')
    for _ in range(20):
        try:
            if current() == expected:
                return
        except (OSError, ValueError, KeyError):
            pass
        time.sleep(0.5)
    raise RuntimeError('Unexpected OSWG health response')


def upgrade(old, new, name, digest):
    original = CONFIG.read_bytes()
    if tomllib.loads(original.decode())['tools'][TOOL] != old:
        raise ValueError('Unexpected mise pin')
    line = re.compile(rb'(?m)^(\s*"github:manhavn/oswg"\s*=\s*")' + re.escape(old.encode()) + rb'"')
    changed, count = line.subn(lambda m: m[1] + new.encode() + b'"', original)
    if count != 1:
        raise ValueError('Missing or ambiguous mise pin')
    archive = download(f'https://github.com/{REPO}/releases/download/v{new}/{name}', 32 << 20, 45)
    if digest != 'sha256:' + hashlib.sha256(archive).hexdigest():
        raise ValueError('GitHub digest mismatch')
    with tarfile.open(fileobj=io.BytesIO(archive), mode='r:gz') as tar:
        member = tar.getmember(name.removesuffix('.tar.gz') + '/oswg')
        if not member.isfile() or member.size > 64 << 20:
            raise ValueError('Invalid binary')
        expected = hashlib.file_digest(tar.extractfile(member), 'sha256').digest()
    run(MISE, 'install', '--system', f'{TOOL}@{new}', timeout=90)
    binary = Path('/usr/local/share/mise/installs/github-manhavn-oswg') / new / 'oswg'
    with binary.open('rb') as f:
        if hashlib.file_digest(f, 'sha256').digest() != expected:
            raise ValueError('Installed binary mismatch')
    if run(binary, 'version') != 'oswg ' + new or CONFIG.read_bytes() != original:
        raise ValueError('Version or config changed')
    try:
        activate(changed, new)
    except Exception:
        activate(original, old)
        raise


def reply(data):
    with socket.fromfd(1, socket.AF_UNIX, socket.SOCK_STREAM) as conn:
        conn.sendall(json.dumps(data).encode())
        conn.shutdown(socket.SHUT_WR)


def main():
    with socket.fromfd(0, socket.AF_UNIX, socket.SOCK_STREAM) as conn:
        conn.settimeout(5)
        request = json.loads(conn.makefile('rb').read(2049))
    old = current()
    result = STATE / 'result'
    with (STATE / 'lock').open('a') as lock:
        try:
            fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
        except BlockingIOError:
            return reply(dict(current=old, running=True))
        if request == {'action': 'status'}:
            data = json.loads(result.read_text()) if result.exists() else {}
            return reply(dict(current=old, **data))
        new, name, digest = latest()
        available = version(new) > version(old)
        if request == {'action': 'check'}:
            return reply(dict(current=old, latest=new, available=available))
        if not available or request != {'action': 'install', 'version': new}:
            return reply(dict(error='Bản cập nhật không còn phù hợp. Hãy kiểm tra lại.'))
        result.write_text(json.dumps(dict(message='Cập nhật bị gián đoạn. Hãy kiểm tra lại.')))
        reply(dict(current=old, running=True))
        try:
            upgrade(old, new, name, digest)
        except Exception:
            traceback.print_exc()
            data = dict(message='Cập nhật thất bại. Kiểm tra phiên bản hiện tại và nhật ký oswg-update.')
        else:
            data = dict(updated=True, message=f'Đã cập nhật thành công lên v{new}.')
        result.write_text(json.dumps(data))


if __name__ == '__main__':
    try:
        main()
    except Exception:
        traceback.print_exc()
        reply(dict(error='Không thể kiểm tra phiên bản. Kiểm tra mạng và thử lại.'))
