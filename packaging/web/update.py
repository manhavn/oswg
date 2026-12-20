"""One authenticated dashboard transaction per systemd socket connection."""
import fcntl
import hashlib
import io
import json
import os
import platform
import re
import shlex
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
INSTALLS = Path('/usr/local/share/mise/installs/github-manhavn-oswg')
MISE = '/usr/local/bin/mise'
HEALTH_PATH = '/api/v1/health'
SERVICE_UNIT = Path('/etc/systemd/system/oswg.service')


class RequestError(Exception):
    """A safe, user-facing validation or policy error."""


def is_version(text):
    return (isinstance(text, str) and len(text) <= 64
            and re.fullmatch(r'(?:0|[1-9][0-9]*)\.(?:0|[1-9][0-9]*)\.(?:0|[1-9][0-9]*)', text) is not None)


def version(text):
    if not is_version(text):
        raise ValueError('Not a stable version')
    return tuple(map(int, text.split('.')))


def download(url, limit, timeout=12):
    with urllib.request.urlopen(url, timeout=timeout) as response:
        data = response.read(limit + 1)
        if len(data) > limit:
            raise ValueError('Response too large')
        return data


def health_url():
    host, port = '127.0.0.1', 8080
    try:
        lines = SERVICE_UNIT.read_text().splitlines()
    except OSError:
        lines = []
    for line in lines:
        if not line.strip().startswith('ExecStart='):
            continue
        try:
            args = shlex.split(line.split('=', 1)[1].strip())
        except ValueError:
            break
        for index, arg in enumerate(args):
            if arg == '--host' and index + 1 < len(args):
                host = args[index + 1]
            elif arg.startswith('--host='):
                host = arg.split('=', 1)[1]
            elif arg == '--port' and index + 1 < len(args):
                port = args[index + 1]
            elif arg.startswith('--port='):
                port = arg.split('=', 1)[1]
        break
    if host in ('0.0.0.0', '::', '[::]', '*'):
        host = '127.0.0.1'
    elif host in ('::1', '[::1]'):
        host = '[::1]'
    elif ':' in host and not host.startswith('['):
        host = f'[{host}]'
    try:
        port = int(port)
        if not 1 <= port <= 65535:
            port = 8080
    except (TypeError, ValueError):
        port = 8080
    return f'http://{host}:{port}{HEALTH_PATH}'

def current():
    return json.loads(download(health_url(), 4096, 2))['version']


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


def pinned_version():
    if not CONFIG.exists():
        return None
    try:
        tools = tomllib.loads(CONFIG.read_text())['tools']
    except (OSError, tomllib.TOMLDecodeError, KeyError) as exc:
        raise RuntimeError('Không đọc được cấu hình mise.') from exc
    pin = tools.get(TOOL) if isinstance(tools, dict) else None
    if pin is not None and not is_version(pin):
        raise RuntimeError('Phiên bản mise đang cấu hình không hợp lệ.')
    return pin


def alias_targets(current_version, pin):
    targets = set()
    if not INSTALLS.is_dir():
        return targets
    for entry in INSTALLS.iterdir():
        if not entry.is_symlink():
            continue
        try:
            resolved = entry.resolve(strict=False)
            if resolved.parent != INSTALLS or not is_version(resolved.name):
                continue
            # mise rebuilds ./X.Y.Z prefix links on uninstall. Its system
            # global link can still point at the pin from before an upgrade.
            if os.readlink(entry) == f'./{resolved.name}':
                major, minor, _ = resolved.name.split('.')
                if entry.name in (major, f'{major}.{minor}'):
                    continue
                if (entry.name == 'global' and pin == current_version
                        and is_version(pin) and (INSTALLS / pin).is_dir()):
                    continue
            targets.add(resolved.name)
        except OSError:
            continue
    return targets


def directory_size(path):
    total = 0
    for item in path.rglob('*'):
        try:
            if item.is_file() and not item.is_symlink():
                total += item.stat().st_size
        except OSError:
            pass
    return total


def installed_versions(current_version):
    if not INSTALLS.is_dir():
        raise RuntimeError('Không tìm thấy thư mục cài đặt mise.')
    pin = pinned_version()
    aliases = alias_targets(current_version, pin)
    entries = [entry for entry in INSTALLS.iterdir()
               if not entry.is_symlink() and entry.is_dir() and is_version(entry.name)]
    entries.sort(key=lambda entry: version(entry.name), reverse=True)
    return dict(
        current=current_version,
        versions=[
            dict(
                version=entry.name,
                current=entry.name == current_version,
                pinned=entry.name == pin,
                aliased=entry.name in aliases,
                removable=entry.name != current_version and entry.name != pin and entry.name not in aliases,
                size_bytes=directory_size(entry),
            )
            for entry in entries
        ],
    )


def remove_version(request, current_version):
    if not isinstance(request, dict) or set(request) != {'action', 'version'} or request['action'] != 'remove':
        raise RequestError('Yêu cầu gỡ phiên bản không hợp lệ.')
    target = request.get('version')
    if not is_version(target):
        raise RequestError('Phiên bản không hợp lệ.')
    if target == current_version:
        raise RequestError('Không thể gỡ phiên bản đang chạy.')
    try:
        pin = pinned_version()
    except RuntimeError as exc:
        raise RequestError('Không kiểm tra được phiên bản mise đang cấu hình.') from exc
    if target == pin:
        raise RequestError('Không thể gỡ phiên bản đang được cấu hình sử dụng.')
    if target in alias_targets(current_version, pin):
        raise RequestError('Không thể gỡ phiên bản đang được mise tham chiếu.')
    path = INSTALLS / target
    if path.is_symlink() or not path.is_dir():
        raise RequestError('Phiên bản này chưa được cài đặt.')
    run(MISE, 'uninstall', '--yes', f'{TOOL}@{target}', timeout=60)
    if path.exists() or path.is_symlink():
        raise RuntimeError('Không thể gỡ thư mục cài đặt.')
    data = installed_versions(current_version)
    data.update(removed=target, message=f'Đã gỡ phiên bản v{target}.')
    return data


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
    action = request.get('action') if isinstance(request, dict) else None
    if not isinstance(action, str) or action not in {'status', 'check', 'install', 'versions', 'remove'}:
        return reply(dict(error='Yêu cầu không hợp lệ.'))
    old = current()
    result = STATE / 'result'
    with (STATE / 'lock').open('a') as lock:
        try:
            fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
        except BlockingIOError:
            if action == 'status':
                return reply(dict(current=old, running=True))
            return reply(dict(error='Hệ thống đang xử lý yêu cầu khác. Vui lòng thử lại.'))
        if action == 'status':
            if request != {'action': 'status'}:
                return reply(dict(error='Yêu cầu không hợp lệ.'))
            data = json.loads(result.read_text()) if result.exists() else {}
            return reply(dict(current=old, **data))
        if action == 'versions':
            if request != {'action': 'versions'}:
                return reply(dict(error='Yêu cầu không hợp lệ.'))
            try:
                return reply(installed_versions(old))
            except Exception:
                traceback.print_exc()
                return reply(dict(error='Không thể đọc danh sách phiên bản. Kiểm tra nhật ký oswg-update.'))
        if action == 'remove':
            try:
                return reply(remove_version(request, old))
            except RequestError as exc:
                return reply(dict(error=str(exc)))
            except Exception:
                traceback.print_exc()
                return reply(dict(error='Không thể gỡ phiên bản. Kiểm tra nhật ký oswg-update.'))
        if action == 'check' and request != {'action': 'check'}:
            return reply(dict(error='Yêu cầu không hợp lệ.'))
        if action == 'install' and (
            not isinstance(request, dict)
            or set(request) != {'action', 'version'}
            or not is_version(request.get('version'))
        ):
            return reply(dict(error='Yêu cầu cập nhật không hợp lệ.'))
        new, name, digest = latest()
        available = version(new) > version(old)
        if action == 'check':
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
        reply(dict(error='Không thể xử lý yêu cầu quản lý phiên bản. Kiểm tra kết nối và thử lại.'))
