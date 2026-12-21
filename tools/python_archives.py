"""Conditional, bounded downloads of the two official Python manual archives only."""
from email.utils import parsedate_to_datetime
import fcntl
import hashlib
from http.client import HTTPSConnection, HTTPException
from ipaddress import ip_address
import json
from math import ceil
import os
import re
import socket
import ssl
from tempfile import NamedTemporaryFile
from time import sleep as pause, time

if __package__:
    from .archive_policy import MAX_BYTES, Robots
    from .manual_archives import INDEX_RESTRICTION, PRODUCT
else:
    from archive_policy import MAX_BYTES, Robots
    from manual_archives import INDEX_RESTRICTION, PRODUCT

HOST = 'docs.python.org'
AGENT = f'{PRODUCT}/1.0'
MAX_ARCHIVE = 80 * 1024 * 1024


def restricted_header(value):
    """Match the agent scope of one X-Robots-Tag field as in src/crawl.rs."""
    applies = True
    for part in re.split('[,;]', value.lower()):
        part = part.strip()
        name, colon, rest = part.partition(':')
        if colon and name and not re.search(r'\s', name):
            if name in ('max-image-preview', 'max-video-preview', 'unavailable_after'):
                continue
            if name != 'max-snippet' and rest:
                applies = name in ('*', PRODUCT.lower())
                part = rest
        if applies and INDEX_RESTRICTION.search(part):
            return True
    return False


def request(path, headers):
    addresses = socket.getaddrinfo(HOST, 443, type=socket.SOCK_STREAM)
    if not addresses or any(not ip_address(addr[4][0]).is_global for addr in addresses):
        raise ValueError('non-public archive destination')
    # Pin the checked address. Keep the hostname for TLS verification and Host.
    context = ssl.create_default_context()
    client = HTTPSConnection(HOST, timeout=45, context=context)
    try:
        with socket.create_connection((addresses[0][4][0], 443), timeout=30) as raw:
            client.sock = context.wrap_socket(raw, server_hostname=HOST)
            client.request('GET', path, headers={'User-Agent': AGENT, **headers})
            with client.getresponse() as response:
                fields = {key.lower(): response.headers.get(key) for key in response.headers}
                if response.status in (429, 503):
                    return response.status, fields, b''
                rules = response.headers.get_all('X-Robots-Tag', [])
                cache = response.headers.get_all('Cache-Control', [])
                if (any(restricted_header(value) for value in rules)
                        or any(re.search(r'\b(noindex|none|no-store)\b', value, re.I) for value in cache)):
                    raise ValueError('origin forbids indexing or storage')
                if response.status != 200:
                    return response.status, fields, b''
                limit = MAX_BYTES if path == '/robots.txt' else MAX_ARCHIVE
                data = response.read(limit + 1)
                if (not data or len(data) > limit or
                        int(fields.get('content-length', len(data))) != len(data)):
                    raise ValueError('truncated or oversized response')
                return response.status, fields, data
    finally:
        client.close()


def atomic_write(path, data):
    with NamedTemporaryFile(dir=path.parent, delete=False) as tmp:
        tmp.write(data)
        tmp.flush()
        os.fsync(tmp.fileno())
    os.replace(tmp.name, path)


def retry_at(value, now):
    if re.fullmatch('[0-9]{1,15}', value):
        return now + max(60, int(value))
    try:
        return max(now + 60, int(parsedate_to_datetime(value).timestamp()))
    except (ValueError, OverflowError, OSError, TypeError):
        return now + 300


def checked_request(cache, path, headers):
    until = cache / 'retry-at'
    try:
        status, fields, data = request(path, headers)
    except (HTTPException, OSError, ValueError) as error:
        atomic_write(until, str(ceil(time()) + 300).encode())
        raise ValueError('archive connection or validation failed') from error
    now = ceil(time())
    accepted = status == 200 or (status == 304 and headers) or (status == 404 and path == '/robots.txt')
    challenged = any(part.strip().lower() == 'challenge'
                     for part in fields.get('cf-mitigated', '').split(','))
    html_policy = path == '/robots.txt' and (data.lstrip().startswith(b'<')
                                              or 'text/html' in fields.get('content-type', '').lower())
    if accepted and not challenged and not html_policy and 'content-range' not in fields:
        return status, fields, data
    atomic_write(until, str(retry_at(fields.get('retry-after', ''), now)).encode())
    raise ValueError(f'archive origin returned HTTP {status}')


def get_archive(cache, series, lang, path):
    dest = cache / f'{series}-{lang}.zip'
    meta = dest.with_suffix('.json')
    headers = {}
    if (dest.is_file() and not dest.is_symlink() and dest.stat().st_size <= MAX_ARCHIVE
            and meta.is_file() and meta.stat().st_size <= 16384):
        entry = json.loads(meta.read_text())
        if entry.get('sha256') == hashlib.sha256(dest.read_bytes()).hexdigest():
            for key, value in [('If-None-Match', entry.get('etag')),
                               ('If-Modified-Since', entry.get('last-modified'))]:
                if value and value.isascii() and value.isprintable() and len(value) < 4096:
                    headers[key] = value
    status, fields, data = checked_request(cache, path, headers)
    if status == 304:
        return dest, 0
    validators = {key: fields.get(key) for key in ['etag', 'last-modified']}
    validators['sha256'] = hashlib.sha256(data).hexdigest()
    atomic_write(dest, data)
    atomic_write(meta, json.dumps(validators).encode())
    return dest, len(data)


def fetch_pair(cache, series):
    if not re.fullmatch(r'3\.\d{1,2}', series):
        raise ValueError('invalid Python series')
    paths = {lang: f'/{prefix}/archives/python-{series}-docs-html.zip'
             for lang, prefix in [('en', '3'), ('ja', 'ja/3')]}
    cache.mkdir(mode=0o700, parents=True, exist_ok=True)
    with (cache / '.download.lock').open('a') as lock:
        fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
        until = cache / 'retry-at'
        if until.exists() and int(until.read_text()) > time():
            raise ValueError('waiting for archive retry interval')
        status, _, body = checked_request(cache, '/robots.txt', {})
        delay = 1
        if status != 404:
            rules = Robots(body.decode('utf-8'), PRODUCT)
            if not all(rules.allowed(path) for path in paths.values()):
                raise ValueError('archive path disallowed or robots.txt unverified')
            delay = max(delay, rules.delay)
        results, downloaded = {}, 0
        for lang, path in paths.items():
            pause(delay)
            results[lang], size = get_archive(cache, series, lang, path)
            downloaded += size
        return results, downloaded
