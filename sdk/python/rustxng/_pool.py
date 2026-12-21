"""One idle HTTP/1.1 connection, owned by a single SDK client."""
from __future__ import annotations

from contextlib import contextmanager
from http.client import HTTPConnection, HTTPSConnection
import select
from threading import Lock
from typing import Iterator
import urllib.parse
import urllib.request


class ConnectionSlot:
    def __init__(self, base_url: str, timeout: float):
        self._origin = urllib.parse.urlsplit(base_url)
        if (self._origin.scheme not in ('http', 'https') or not self._origin.hostname
                or self._origin.username is not None or self._origin.port == 0):
            raise ValueError('connection reuse requires an HTTP(S) origin without credentials')
        self._timeout = timeout
        self._lock = Lock()
        self._idle: HTTPConnection | None = None
        self._generation = 0

    def direct(self, request: urllib.request.Request) -> bool:
        origin = self._origin
        if request.type != origin.scheme or request.host != origin.netloc:
            return False
        proxies = urllib.request.getproxies()
        return (not (proxies.get(origin.scheme) or proxies.get('all'))
                or urllib.request.proxy_bypass(origin.netloc))

    def close(self) -> None:
        with self._lock:
            self._generation += 1
            idle, self._idle = self._idle, None
        if idle is not None:
            idle.close()

    @contextmanager
    def borrow(self) -> Iterator[HTTPConnection]:
        with self._lock:
            connection, self._idle = self._idle, None
            generation = self._generation
        if connection is not None:
            # A peer can close an idle socket without a Connection header.
            # Check before writing. Never retry once a request may have left.
            sock = connection.sock
            try:
                stale = sock is None or bool(select.select([sock], [], [], 0)[0])
            except (OSError, ValueError):
                stale = True
            if stale:
                connection.close()
                connection = None
        if connection is None:
            cls = HTTPSConnection if self._origin.scheme == 'https' else HTTPConnection
            connection = cls(self._origin.netloc, timeout=self._timeout)
        try:
            yield connection
            if connection.sock is not None:
                with self._lock:
                    if generation == self._generation and self._idle is None:
                        self._idle, connection = connection, None
        finally:
            if connection is not None:
                connection.close()
