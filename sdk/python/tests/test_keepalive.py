"""Wire checks for a client-local, opt-in HTTP connection."""
from concurrent.futures import ThreadPoolExecutor
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path
import socket
import sys
import threading
import unittest
from unittest.mock import patch

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
from rustxng import RustXNGClient, RustXNGError, RustXNGHTTPError


class Handler(BaseHTTPRequestHandler):
    protocol_version = 'HTTP/1.1'

    def log_message(self, *args):
        pass

    def do_GET(self):
        auth = self.headers.get('Authorization')
        self.server.calls.append((auth, self.client_address[1]))
        self.rfile.read(int(self.headers.get('Content-Length', 0)))
        if self.path == '/lost':
            self.close_connection = True
            self.connection.shutdown(socket.SHUT_RDWR)
            return
        if auth == 'redirect':
            self.send_response(307)
            self.send_header('Location', '/other')
        else:
            self.send_response(200)
        self.send_header('Content-Length', '2')
        if auth == 'close':
            self.send_header('Connection', 'close')
        self.end_headers()
        self.wfile.write(b'OK')

    do_POST = do_GET


class KeepAlive(unittest.TestCase):
    def setUp(self):
        server = ThreadingHTTPServer(('127.0.0.1',0), Handler)
        server.calls = []
        self.calls = server.calls
        self.url = 'http://127.0.0.1:' + str(server.server_port)
        self.addCleanup(server.server_close)
        self.addCleanup(server.shutdown)
        threading.Thread(target=server.serve_forever,kwargs={'poll_interval':0.01},daemon=True).start()
        self.enterContext(patch('urllib.request.getproxies',return_value={}))

    def client(self, key, **options):
        return self.enterContext(RustXNGClient(self.url, timeout=2, headers={'Authorization':key},
                                               reuse_connections=True, **options))

    def test_client_local_reuse_and_close(self):
        a, b = self.client('a'), self.client('b')
        for client in [a,b,a,b]:
            self.assertEqual(client.healthz(), 'OK')
        self.assertEqual(self.calls[:2],self.calls[2:])
        self.assertNotEqual(self.calls[0][1],self.calls[1][1])
        a.close()
        a.healthz()
        self.assertNotEqual(self.calls[0],self.calls[4])

    def test_no_reuse_for_default_proxy_redirects_or_peer_close(self):
        for client in (RustXNGClient(self.url),self.client('close'),self.client('follow',follow_redirects=True)):
            client.healthz()
            client.healthz()
            self.assertNotEqual(self.calls[-1],self.calls[-2])
        client = self.client('proxy')
        with patch('urllib.request.getproxies',return_value={'http':'http://proxy.invalid'}), \
             patch('urllib.request.proxy_bypass',return_value=False), \
             patch.object(client,'_urlopen',side_effect=RustXNGError('legacy proxy')) as opener:
            with self.assertRaisesRegex(RustXNGError,'legacy proxy'):
                client.healthz()
            opener.assert_called_once()

    def test_lost_submission_and_redirect_are_not_replayed(self):
        client = self.client('submit')
        client.healthz()
        with self.assertRaises(RustXNGError):
            client._fetch('POST','/lost',json_body={'fixture':True})
        self.assertEqual(len(self.calls),2)
        self.assertEqual(self.calls[0],self.calls[1])
        self.assertEqual(client.healthz(),'OK')
        self.assertNotEqual(self.calls[1],self.calls[2])
        with self.assertRaises(RustXNGHTTPError):
            self.client('redirect').healthz()
        self.assertEqual(len(self.calls),4)

    def test_parallel_calls_do_not_interleave(self):
        client=self.client('parallel')
        with ThreadPoolExecutor(max_workers=4) as workers:
            results=list(workers.map(lambda _:client.healthz(),range(20)))
        self.assertEqual(results,['OK']*20)
        self.assertEqual(len(self.calls),20)
