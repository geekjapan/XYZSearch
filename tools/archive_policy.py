"""Offline robots.txt checks for archive tools. Match the crawler in src/robots.rs."""
from dataclasses import dataclass, field
from ipaddress import IPv4Address
from math import isfinite
import re
import string
from urllib.parse import quote, urlsplit

MAX_BYTES = 500 * 1024


def _normalize(value):
    """Decode only unreserved octets. Keep escaped separators and wildcards literal."""
    def escape(match):
        char = chr(int(match[1], 16))
        if char.isascii() and (char.isalnum() or char in '-._~'):
            return char
        return match[0].upper()

    return re.sub(r'%([0-9a-fA-F]{2})', escape, quote(value, safe=string.printable))


def _http_url(parts):
    host = parts.hostname
    if (parts.scheme not in ('http', 'https') or not host or len(host) > 254 or '%' in host
            or parts.username is not None or parts.port == 0 or parts.netloc.endswith(':')):
        return False
    if ':' in host:
        return re.fullmatch(r'\[[0-9a-fA-F:.]+\](?::[0-9]+)?', parts.netloc) is not None
    domain = host.encode('idna').decode('ascii').removesuffix('.')
    if re.fullmatch(r'[0-9.]+', domain):
        return str(IPv4Address(domain)) == domain
    return len(domain) <= 253 and all(re.fullmatch(r'[a-z0-9](?:[a-z0-9-]{0,61}[a-z0-9])?', label)
                                      for label in domain.split('.'))


def _target(url):
    if (not isinstance(url, str) or not url or not url.isprintable() or url.startswith('//')
            or re.search(r'[\s\\<>"{}^|\x60]|%(?![0-9a-fA-F]{2})', url)):
        return None
    try:
        parts = urlsplit(url)
        if not url.startswith('/') and not _http_url(parts):
            return None
        path = _normalize(parts.path or '/')
        if any(part in ('.', '..') for part in path.split('/')):
            return None
        if '?' in url.partition('#')[0]:
            path += '?' + _normalize(parts.query)
        return path
    except ValueError:
        return None


def _matches(pattern, target):
    """Search consecutive literal pieces without backtracking over stars."""
    anchored = pattern.endswith('$')
    parts = pattern.removesuffix('$').split('*')
    if not target.startswith(parts[0]):
        return False
    if len(parts) == 1:
        return not anchored or target == parts[0]
    pos = len(parts[0])
    for part in parts[1:]:
        if part:
            found = target.find(part, pos)
            if found < 0:
                return False
            pos = found + len(part)
    return not anchored or target.endswith(parts[-1])


@dataclass
class _Group:
    priority: int = -1
    rules: list[tuple[int, bool, str]] = field(default_factory=list)
    delay: float = 0.0


def _groups(text, product):
    groups = []
    metadata_only = True
    reading_agents = False
    for raw in text.split('\n'):
        line = raw.lstrip('\ufeff').partition('#')[0].strip()
        if not line:
            continue
        key, separator, value = line.partition(':')
        key, value = key.strip().lower(), value.strip()
        if not separator or not re.fullmatch(r'[a-z][a-z0-9_-]*', key) or '<' in value or '>' in value:
            return []
        if key == 'sitemap':
            if value.startswith('/') or _target(value) is None:
                return []
            continue
        metadata_only = False
        if key == 'user-agent':
            if not value:
                return []
            if not reading_agents:
                groups.append(_Group())
            reading_agents = True
            if value == '*' or value.lower() in product:
                priority = 0 if value == '*' else len(value)
                groups[-1].priority = max(groups[-1].priority, priority)
            continue
        reading_agents = False
        if key not in ('allow', 'disallow', 'crawl-delay', 'request-rate'):
            continue
        if not groups:
            return []
        group = groups[-1]
        if key in ('allow', 'disallow'):
            if value:
                if not value.startswith(('/', '*')):
                    return []
                pattern = _normalize(value)
                group.rules.append((len(pattern), key == 'allow', pattern))
        else:
            if key == 'request-rate':
                rate = re.fullmatch(r'[0-9]+\s*/\s*([0-9]+)', value)
                if not rate:
                    return []
                value = rate[1]
            try:
                delay = float(value)
            except ValueError:
                return []
            if not isfinite(delay) or delay < 0:
                return []
            group.delay = max(group.delay, delay)
    return [_Group()] if metadata_only else groups


class Robots:
    """An unverified policy denies every URL. The caller owns HTTP status checks."""

    def __init__(self, robots_text: str, agent: str = 'XYZSearch'):
        self.delay = 0.0
        self._rules = None
        if (not isinstance(robots_text, str) or not isinstance(agent, str) or not agent.strip()
                or len(robots_text) > MAX_BYTES or not robots_text.lstrip('\ufeff').strip()
                or re.search(r'[\x00-\x08\x0b\x0c\x0e-\x1f\x7f-\x9f\ud800-\udfff\ufffd]|\r(?!\n|$)', robots_text)
                or len(robots_text.encode('utf-8')) > MAX_BYTES):
            return
        groups = _groups(robots_text, agent.strip().lower())
        if not groups:
            return
        best = max(0, max(group.priority for group in groups))
        chosen = [group for group in groups if group.priority == best]
        self.delay = max((group.delay for group in chosen), default=0.0)
        self._rules = sorted((rule for group in chosen for rule in group.rules), reverse=True)

    def allowed(self, url: str) -> bool:
        if self._rules is None:
            return False
        target = _target(url)
        if target is None:
            return False
        for _, allow, pattern in self._rules:
            if _matches(pattern, target):
                return allow
        return True
