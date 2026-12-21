"""Verify, publish and roll back immutable generations without stopping XYZSearch."""
import argparse
from contextlib import contextmanager
import fcntl
import hashlib
import json
import os
from pathlib import Path
import re
import secrets
import shutil
import signal
import socket
import subprocess
import tempfile
import time

from compare_firecrawl import origin, request
from index_update import command
import quality_gate

LOCKS = {'index/.tantivy-meta.lock', 'index/.tantivy-writer.lock'}


def sha(path):
    digest = hashlib.sha256()
    with path.open('rb') as src:
        for data in iter(lambda: src.read(1024 * 1024), b''):
            digest.update(data)
    return digest.hexdigest()


def files(folder):
    result = {}
    for path in [folder / 'quality.json', folder / 'sources.json', *(folder / 'index').rglob('*')]:
        key = path.relative_to(folder).as_posix()
        if path.is_symlink() or not (path.is_dir() or path.is_file()):
            raise ValueError('linked or non-regular release entry')
        if path.is_file() and key not in LOCKS:
            result[key] = sha(path)
    return result


def sync_dir(directory):
    fd = os.open(directory, os.O_RDONLY | os.O_DIRECTORY)
    try:
        os.fsync(fd)
    finally:
        os.close(fd)


def sync_generation(folder):
    """Flush children before the directory is published by rename."""
    for path in folder.rglob('*'):
        if path.is_file():
            with path.open('rb') as handle:
                os.fsync(handle.fileno())
    for directory in sorted((p for p in folder.rglob('*') if p.is_dir()), reverse=True):
        sync_dir(directory)
    sync_dir(folder)


def references(store):
    path = store / 'xyz-active'
    if path.is_symlink():
        raise ValueError('linked pointer')
    if not path.exists():
        if (store / 'xyz-previous').exists():
            raise ValueError('active pointer missing, inspect previous release')
        return None, None
    if path.stat().st_size > 130:
        raise ValueError('invalid pointer size')
    ids = path.read_text().splitlines()
    if len(ids) not in (1, 2) or any(not re.fullmatch('[a-f0-9]{64}', x) for x in ids):
        raise ValueError('invalid generation identifier')
    return ids[0], ids[1] if len(ids) > 1 else None


def set_pointer(store, key, stamp):
    with tempfile.NamedTemporaryFile('w', dir=store, delete=False) as f:
        f.write(stamp + '\n')
        f.flush()
        os.fsync(f.fileno())
    try:
        os.replace(f.name, store / key)
        sync_dir(store)
    finally:
        Path(f.name).unlink(missing_ok=True)


def verify(indexer, index, expected):
    report = command(indexer, index, 'verify')
    meta = json.loads((index / 'index-meta.json').read_text())
    if (not report['ok'] or not report['checksum_ok'] or report['warnings']
            or report['schema_version'] != 4 or meta.get('tokenizer_version') != 4
            or meta.get('schema_version') != 4 or expected < 1 or report['num_docs'] != expected):
        raise ValueError('v4 schema, tokenizer, document count or checksum failed')
    return report['total_bytes']


def checked(args, stamp):
    folder = args.store / 'generations' / stamp
    manifest = folder / 'manifest.json'
    if (folder.is_symlink() or (folder / 'index').is_symlink() or manifest.is_symlink()
            or not manifest.is_file() or sha(manifest) != stamp):
        raise ValueError('invalid generation manifest')
    data = json.loads(manifest.read_bytes())
    if data['format_version'] != 1 or data['files'] != files(folder):
        raise ValueError('release file checksums differ')
    verify(args.indexer, folder / 'index', data['documents'])
    quality = json.loads((folder / 'quality.json').read_bytes())
    if not quality_gate.validate_report(quality):
        raise ValueError('invalid release quality report')
    return quality


def wait_ready(server, stamp=None, child=None):
    deadline = time.monotonic() + 30
    while time.monotonic() < deadline:
        if child is not None and child.poll() is not None:
            raise ValueError('validation server exited')
        try:
            status, data = request(server, None, '/readyz', None, 1)
            if (status == 200 and data.get('ready') is True and data.get('local_index') is True
                    and (stamp is None or data.get('generation') == stamp)):
                return
        except (OSError, ValueError):
            pass
        time.sleep(.05)
    raise ValueError('server did not acknowledge the expected generation')


@contextmanager
def isolated(binary, index, jobs=None, allow_fetch=False):
    with tempfile.TemporaryDirectory() as tmp, socket.socket() as sock:
        sock.bind(('127.0.0.1', 0))
        port = sock.getsockname()[1]
        sock.close()
        server = origin(f'http://127.0.0.1:{port}')
        token = secrets.token_hex(32)
        config = Path(tmp) / 'gate.toml'
        config.write_text('[search]\nlocal_index_path=' + json.dumps(str(index.resolve()), ensure_ascii=False)
                          + '\nwikipedia_index_path=""\n[mcp]\nauth_token="' + token + '"\n')
        # A clean profile with a per-process secret. Never inherit provider keys.
        env = dict(PATH=os.environ['PATH'], HOME=tmp, RUST_LOG='error', XYZ_TOOLS='full',
                   XYZ_JOB_DIR=str(jobs or tmp), XYZ_ALLOW_INDEX='0',
                   XYZ_ALLOW_FETCH='1' if allow_fetch else '0')
        child = subprocess.Popen([binary, 'serve', '--profile', 'clean', '--config', config,
                                  '--bind', '127.0.0.1', '--port', str(port)],
                                 env=env, cwd=tmp, stdout=subprocess.DEVNULL)
        try:
            wait_ready(server, child=child)
            yield server, token, child
        finally:
            if child.poll() is None:
                child.terminate()
                try:
                    child.wait(timeout=8)
                except subprocess.TimeoutExpired:
                    child.kill()
                    child.wait()


def measure(binary, index, previous):
    with isolated(binary, index) as (server, token, _):
        return quality_gate.run(server, token, previous)


def prepare(args, previous):
    source = args.candidate / 'index'
    sources = args.candidate / 'sources.json'
    if source.is_symlink() or sources.is_symlink() or not sources.is_file():
        raise ValueError('invalid candidate')
    size = verify(args.indexer, source, args.expected_docs)
    if shutil.disk_usage(args.store).free < size + sources.stat().st_size + args.reserve_bytes:
        raise ValueError('insufficient free space')
    parent = args.store / 'generations'
    with tempfile.TemporaryDirectory(dir=args.store) as work:
        tmp = Path(work) / 'next'
        tmp.mkdir()
        index = tmp / 'index'
        command(args.indexer, source, 'backup', index)
        (index / 'backup-manifest.json').unlink()
        shutil.copyfile(sources, tmp / 'sources.json')
        history = json.loads((tmp / 'sources.json').read_bytes())
        if history.get('schema') != 1 or not isinstance(history.get('scopes'), dict):
            raise ValueError('invalid candidate history')
        verify(args.indexer, index, args.expected_docs)
        quality = measure(args.binary, index, previous)
        if not quality_gate.validate_report(quality) or quality_gate.failures(quality, previous):
            raise ValueError('bilingual quality gate failed')
        (tmp / 'quality.json').write_text(json.dumps(quality, sort_keys=True))
        manifest = tmp / 'manifest.json'
        manifest.write_text(json.dumps(dict(format_version=1, documents=args.expected_docs,
                                            files=files(tmp)), sort_keys=True))
        stamp = sha(manifest)
        sync_generation(tmp)
        if not (parent / stamp).exists():
            tmp.rename(parent / stamp)
            sync_dir(parent)
        checked(args, stamp)
        return stamp


def activate(args, current, previous, target):
    if current == target:
        return
    if current:
        set_pointer(args.store, 'xyz-previous', current)
    # One rename commits both references. xyz-previous is only for disaster recovery.
    set_pointer(args.store, 'xyz-active', target + ('\n' + current if current else ''))
    if not args.pid:
        return
    try:
        os.kill(args.pid, signal.SIGHUP)
        wait_ready(args.origin, target)
    except (ValueError, OSError):
        set_pointer(args.store, 'xyz-active', current + ('\n' + previous if previous else ''))
        os.kill(args.pid, signal.SIGHUP)
        raise


def execute(argv=None):
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('action', choices=['publish', 'rollback', 'status'])
    parser.add_argument('--store', required=True, type=Path)
    parser.add_argument('--candidate', type=Path)
    parser.add_argument('--binary', default='xyzsearch')
    parser.add_argument('--indexer', default='rustxng-index')
    parser.add_argument('--expected-docs', type=int)
    parser.add_argument('--reserve-bytes', type=int, default=64 * 1024 * 1024)
    parser.add_argument('--bootstrap', action='store_true')
    parser.add_argument('--pid', type=int)
    parser.add_argument('--origin', type=origin)
    args = parser.parse_args(argv)
    if args.action == 'publish' and (not args.candidate or not args.expected_docs):
        parser.error('publish needs --candidate and --expected-docs')
    if args.reserve_bytes < 0 or (args.pid is None) != (args.origin is None):
        parser.error('specify a nonnegative reserve and pair --pid with --origin')
    if args.bootstrap and (args.pid or args.action != 'publish'):
        parser.error('bootstrap is for the first offline publication')
    if args.pid is not None and (args.pid <= 1 or args.origin.hostname not in ('127.0.0.1', '::1')):
        parser.error('use a local server process and loopback origin')
    args.binary = shutil.which(args.binary) or args.binary
    if '/' in args.binary:
        args.binary = str(Path(args.binary).resolve())
    args.store.mkdir(mode=0o700, parents=True, exist_ok=True)
    parent = args.store / 'generations'
    if parent.is_symlink() or args.store.is_symlink() or (args.store / 'meta.json').exists():
        raise ValueError('use a dedicated release directory')
    parent.mkdir(mode=0o700, exist_ok=True)
    with (args.store / '.publish.lock').open('a') as lock:
        fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
        active, previous = references(args.store)
        if args.action == 'status':
            if active:
                checked(args, active)
            if previous:
                checked(args, previous)
            return dict(active=active, previous=previous)
        if args.bootstrap != (active is None) or (args.bootstrap and previous):
            raise ValueError('bootstrap must be used only on the initial publication')
        if args.pid:
            if not os.path.samefile(f'/proc/{args.pid}/exe', args.binary):
                raise ValueError('wrong server executable')
            wait_ready(args.origin, active)
        if args.action == 'rollback':
            if not previous:
                raise ValueError('no previous release')
            checked(args, previous)
            try:
                checked(args, active)
            except (OSError, ValueError, TypeError, KeyError, RecursionError):
                if args.pid:
                    raise ValueError('repair a damaged release with an offline rollback') from None
                # No other generation has been verified. Preserve the recovery
                # reference even across interruption between these two renames.
                set_pointer(args.store, 'xyz-previous', previous)
                set_pointer(args.store, 'xyz-active', previous)
                return dict(active=previous, previous=None)
            target = previous
        else:
            quality = checked(args, active) if active else None
            target = prepare(args, quality)
        activate(args, active, previous, target)
        return dict(active=target, previous=references(args.store)[1])


if __name__ == '__main__':
    os.umask(0o077)
    try:
        print(json.dumps(execute()))
    except (OSError, ValueError, TypeError, KeyError, RecursionError) as error:
        raise SystemExit(f'index release refused: {error}')
