"""Collect the release's attribution and notices without copying its source bodies."""

import hashlib
import json
import re
from pathlib import Path

RIGHTS_NAME = re.compile(r'(?i)license|copy(right|left)|notice|authors|^([AL]?GPL|GFDL|BSD|MIT|Apache)')
SYSTEM = {'linux', 'man-pages', 'kubernetes', 'systemd'}
DOTNET = 'https://github.com/dotnet/dotnet-api-docs'


def sha(path):
    if path.is_symlink():
        raise ValueError('unexpected link')
    with path.open('rb') as stream:
        return hashlib.file_digest(stream, 'sha256').hexdigest()


def relative(name):
    if not isinstance(name, str) or not re.fullmatch(r'[A-Za-z0-9_.+/-]{1,256}', name):
        raise ValueError('invalid notice name')
    if any(part in ('', '.', '..') for part in name.split('/')):
        raise ValueError('unsafe notice path')
    return Path(name)


def regular(folder, name):
    path = folder
    for part in relative(name).parts:
        path /= part
        if path.is_symlink():
            raise ValueError('linked notice')
    return path


def notice_bytes(file):
    if (
        not RIGHTS_NAME.search(file.name)
        or not file.is_file()
        or not 0 < file.stat().st_size <= 512 * 1024
    ):
        raise ValueError('missing or invalid attribution file')
    return file.read_bytes()


class Credits:
    """Normalize each source builder's credit references to paths inside the candidate."""

    def __init__(self, out):
        self.out = out
        self.hashes = {}
        self.seen = {}

    def add(self, name, data):
        dest = self.out / relative(name)
        if not name.startswith('rights/') or not RIGHTS_NAME.search(dest.name):
            raise ValueError('not a rights file')
        checksum = hashlib.sha256(data).hexdigest()
        if name in self.hashes:
            if self.hashes[name] != checksum:
                raise ValueError('conflicting notices')
            return
        if not 0 < len(data) <= 512 * 1024 or len(self.hashes) >= 1024:
            raise ValueError('notice limit exceeded')
        dest.parent.mkdir(parents=True, exist_ok=True)
        with dest.open('xb') as stream:
            stream.write(data)
        self.hashes[name] = checksum

    def _copy(self, folder, name, directory):
        key = (folder, name, directory)
        if key in self.seen:
            return self.seen[key]
        source = regular(folder, name)
        dest = name if name.startswith('rights/') else 'rights/' + name
        if directory:
            if not source.is_dir():
                raise ValueError('missing notice directory')
            children = sorted(source.rglob('*'))
            if any(p.is_symlink() for p in children) or not any(p.is_file() for p in children):
                raise ValueError('invalid notice directory')
            for file in children:
                if not file.is_dir():
                    self.add(dest + '/' + file.relative_to(source).as_posix(), notice_bytes(file))
        else:
            self.add(dest, notice_bytes(source))
        self.seen[key] = dest
        return dest

    def collect(self, folder, entry):
        item = references(entry)
        for key in ('notice', 'license_dir', 'third_party_notice'):
            if key in item:
                item[key] = self._copy(folder, item[key], key == 'license_dir')
        return item


def references(entry):
    item = entry.copy()
    source = item['source']
    if source in SYSTEM:
        item.setdefault('license_dir', f'licenses/{source}')
    elif source == DOTNET:
        item.setdefault('notice', 'LICENSE')
        item.setdefault('third_party_notice', 'ThirdPartyNotices')
    return item


def check_notices(folder, notices, source):
    if not isinstance(notices, dict) or len(notices) > 1024:
        raise ValueError('invalid notices')
    # A directory is copied recursively when its first page is retained.
    # A stale file list must not silently propagate new or replaced notices.
    prefix = 'licenses' if source else 'rights'
    root = folder / prefix
    if root.is_symlink() or (root.exists() and not root.is_dir()):
        raise ValueError('invalid notice directory')
    for file in root.rglob('*'):
        if file.is_symlink() or (not file.is_dir() and file.relative_to(folder).as_posix() not in notices):
            raise ValueError('unlisted notice')
    for name, checksum in notices.items():
        data = notice_bytes(regular(folder, name))
        if (
            not name.startswith(prefix + '/')
            and (not source or '/' in name)
            or hashlib.sha256(data).hexdigest() != checksum
        ):
            raise ValueError('notice checksum mismatch')


def check_credits(folder, expected, *, source=False):
    if folder.is_symlink() or sha(folder / 'report.json') != expected:
        raise ValueError('unexpected selection report')
    report = json.loads((folder / 'report.json').read_bytes())
    if sha(folder / 'manifest.jsonl') != report['manifest_sha256']:
        raise ValueError('invalid manifest checksum')
    notices = report.get('notices_sha256')
    check_notices(folder, notices, source)
    with (folder / 'manifest.jsonl').open('rb') as stream:
        count = 0
        while line := stream.readline((2 << 20) + 1):
            if len(line) > 2 << 20:
                raise ValueError('oversize credit record')
            item = references(json.loads(line))
            count += 1
            for key in ('notice', 'third_party_notice'):
                if key in item and item[key] not in notices:
                    raise ValueError('unresolved notice')
            if 'license_dir' in item and not any(
                name.startswith(item['license_dir'] + '/') for name in notices
            ):
                raise ValueError('unresolved notice folder')
    expected_count = report.get('urls', report.get('accepted', count)) if source else report['selected']
    if count != expected_count:
        raise ValueError('incomplete attribution')
    return report


def copy_credits(source, target, expected):
    report = check_credits(source, expected)
    target.mkdir(mode=0o700)
    for name in ('report.json', 'manifest.jsonl', *report['notices_sha256']):
        dest = target / relative(name)
        dest.parent.mkdir(parents=True, exist_ok=True)
        with regular(source, name).open('rb') as src, dest.open('xb') as out:
            while block := src.read(1024**2):
                out.write(block)
    check_credits(target, expected)
