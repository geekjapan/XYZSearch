"""Provision and transfer a checked read-only generation to a loopback standby."""
import argparse
import fcntl
import hashlib
import json
import os
from pathlib import Path
import re
import secrets
import shutil
import tempfile
import time
import tomllib

from compare_firecrawl import origin, request
import index_release as releases


def private_write(path, body):
    with os.fdopen(os.open(path, os.O_WRONLY | os.O_CREAT | os.O_EXCL, 0o600), 'wb') as out:
        out.write(body)
        out.flush()
        os.fsync(out.fileno())


def init(target):
    target.mkdir(mode=0o700, exist_ok=False)
    store = target.resolve() / 'store'
    store.mkdir(mode=0o700)
    token = 'xyz_' + secrets.token_hex(32)
    config = (
        '[search]\nlocal_index_path=' + json.dumps(str(store), ensure_ascii=False)
        + '\nwikipedia_index_path=""\n[mcp]\nauth_token="xyz_' + secrets.token_hex(32)
        + '"\n[[mcp.agents]]\nname="standby"\ntools=["search"]\nfetch=false\ntoken="'
        + token + '"\n')
    private_write(target / 'reader.toml', config.encode())
    private_write(target / 'reader.token', token.encode())
    return dict(initialized=True)


def copy_generation(args, base, dest, stamp):
    """Copy only checked members, including no locks or unrelated settings."""
    folder = base / 'generations' / stamp
    if (base / 'generations').is_symlink():
        raise ValueError('invalid generation root')
    releases.checked(argparse.Namespace(store=base, indexer=args.indexer), stamp)
    target = dest / 'generations' / stamp
    target.mkdir(mode=0o700, parents=True)
    for name in ['manifest.json', *releases.files(folder)]:
        file = target / name
        file.parent.mkdir(mode=0o700, exist_ok=True, parents=True)
        shutil.copyfile(folder / name, file)
        with file.open('rb') as src:
            os.fsync(src.fileno())
    for directory in sorted((p for p in target.rglob('*') if p.is_dir()), reverse=True):
        releases.sync_dir(directory)
    releases.sync_dir(target)
    releases.checked(argparse.Namespace(store=dest, indexer=args.indexer), stamp)
    return target


def export(args):
    if (args.bundle.exists() or args.bundle.is_symlink() or args.settings.is_symlink()
            or args.settings.stat().st_mode & 0o077 or args.origin.hostname not in ('127.0.0.1', '::1')):
        raise ValueError('use a new export directory, private settings and a loopback primary')
    settings = tomllib.loads(args.settings.read_text(encoding='utf-8'))
    if not args.source.samefile(settings['search']['local_index_path']):
        raise ValueError('primary store does not match settings')
    stamp, _ = releases.references(args.source)
    if not stamp:
        raise ValueError('no active generation')
    releases.wait_ready(args.origin, stamp)
    readers = set()
    for name in args.reader:
        agents = [a for a in settings['mcp']['agents'] if a.get('name') == name]
        if len(agents) != 1 or 'search' not in agents[0].get('tools', []):
            raise ValueError('reader lacks explicit search permission')
        token = agents[0]['token']
        if not re.fullmatch(r'xyz_[a-zA-Z0-9_-]{32,}', token):
            raise ValueError('use dedicated high-entropy credentials')
        code, result = request(args.origin, token, '/v2/search',
                               dict(query='Python', mode='local', limit=1), 5)
        if code != 200 or result.get('success') is not True or result.get('fallbackUsed') is not False:
            raise ValueError('primary did not confirm local search permission')
        readers.add(hashlib.sha256(token.encode()).hexdigest())
    with tempfile.TemporaryDirectory(dir=args.bundle.parent) as tmp:
        folder = Path(tmp) / 'ready'
        copy_generation(args, args.source, folder, stamp)
        releases.wait_ready(args.origin, stamp)
        data = json.dumps(dict(generation=stamp, readers=sorted(readers), verified_at=int(time.time())),
                          sort_keys=True).encode()
        private_write(folder / 'grants.json', data)
        folder.rename(args.bundle)
    return dict(grants_sha256=hashlib.sha256(data).hexdigest(), generation=stamp, readers=len(readers))


def sync(args):
    policy = args.bundle / 'grants.json'
    if (args.target.is_symlink() or args.bundle.is_symlink() or policy.is_symlink()
            or not policy.is_file() or policy.stat().st_size > 65536):
        raise ValueError('invalid standby grant path')
    with policy.open('rb') as stream:
        raw = stream.read(65537)
    if len(raw) > 65536 or hashlib.sha256(raw).hexdigest() != args.expect:
        raise ValueError('grant digest mismatch')
    state = json.loads(raw)
    stamp = state['generation']
    if (not re.fullmatch('[a-f0-9]{64}', stamp) or type(state['verified_at']) is not int
            or not 0 <= time.time() - state['verified_at'] < 86400
            or not isinstance(state['readers'], list) or not state['readers']
            or not all(re.fullmatch('[a-f0-9]{64}', h) for h in state['readers'])):
        raise ValueError('invalid or expired standby permissions')
    args.store = args.target / 'store'
    parent = args.store / 'generations'
    if args.store.is_symlink() or parent.is_symlink():
        raise ValueError('linked standby store')
    parent.mkdir(mode=0o700, exist_ok=True)
    with (args.store / '.publish.lock').open('a') as lock, tempfile.TemporaryDirectory(dir=args.target) as tmp:
        fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
        grants = args.target / 'grants.json'
        if grants.exists() and json.loads(grants.read_bytes())['verified_at'] > state['verified_at']:
            raise ValueError('older authorization snapshot')
        active, previous = releases.references(args.store)
        staged = copy_generation(args, args.bundle, Path(tmp), stamp)
        if not (parent / stamp).exists():
            staged.rename(parent / stamp)
            releases.sync_dir(parent)
        releases.checked(args, stamp)
        pending = Path(tmp) / 'grants.json'
        private_write(pending, raw)
        releases.activate(args, active, previous, stamp)
        os.replace(pending, grants)
        releases.sync_dir(args.target)
    return dict(active=stamp, readers=len(state['readers']), verified_at=state['verified_at'])


def execute(argv=None):
    parser = argparse.ArgumentParser(description=__doc__)
    sub = parser.add_subparsers(required=True, dest='action')
    setup = sub.add_parser('init')
    setup.add_argument('--target', required=True, type=Path)
    prepare = sub.add_parser('export')
    prepare.add_argument('--settings', required=True, type=Path)
    prepare.add_argument('--source', required=True, type=Path)
    prepare.add_argument('--reader', required=True, action='append')
    prepare.add_argument('--origin', type=origin, required=True)
    install = sub.add_parser('sync')
    install.add_argument('--target', required=True, type=Path)
    install.add_argument('--expect', required=True, help='digest reported by the authenticated primary')
    install.set_defaults(pid=None)
    for opt in (prepare, install):
        opt.add_argument('--bundle', required=True, type=Path)
        opt.add_argument('--indexer', default='rustxng-index')
    args = parser.parse_args(argv)
    if args.action == 'init':
        return init(args.target)
    return export(args) if args.action == 'export' else sync(args)


if __name__ == '__main__':
    os.umask(0o077)
    try:
        print(json.dumps(execute()))
    except (OSError, ValueError, TypeError, KeyError, RecursionError) as error:
        # Parsing diagnostics and paths must not reveal credential data.
        raise SystemExit(f'standby update refused ({type(error).__name__})')
