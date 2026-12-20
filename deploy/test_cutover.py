"""Check the initial Azure credentials without using an existing deployment."""
import os
from http.server import BaseHTTPRequestHandler, HTTPServer
from pathlib import Path
import subprocess
import sys
import tempfile
import threading
import tomllib
import unittest


class Cutover(unittest.TestCase):
    def test_azure_container_needs_a_working_index(self):
        try:
            import yaml
        except ImportError:
            self.skipTest('Install PyYAML to test the Azure Compose health check')

        class Handler(BaseHTTPRequestHandler):
            def do_GET(self):
                self.send_response(self.server.status)
                self.end_headers()
                self.wfile.write(self.server.payload)

            def log_message(self, *args):
                pass

        config = Path(__file__).with_name('cutover') / 'azure.yaml'
        service = yaml.load(config.read_text(), Loader=yaml.BaseLoader)['services']['xyzsearch']
        command, *args = service['healthcheck']['test']
        self.assertEqual(command, 'CMD')
        with HTTPServer(('127.0.0.1', 0), Handler) as server:
            args = [a.replace('8080', str(server.server_port)) for a in args]
            worker = threading.Thread(target=server.serve_forever, args=(.01,))
            worker.start()
            try:
                good = b'{"ready":true, "local_index":true}'
                for code, payload, ok in [
                    (200, good, True),
                    (200, b'{"ready":true,"local_index":false}', False),
                    (200, b'{"ready":false,"local_index":true}', False),
                    (503, good, False),
                    (200, b'{}', False),
                ]:
                    with self.subTest(code=code, payload=payload):
                        server.status, server.payload = code, payload
                        result = subprocess.run(args, capture_output=True, timeout=5)
                        self.assertEqual(result.returncode == 0, ok)
            finally:
                server.shutdown()
                worker.join()

    def test_init_settings_is_container_ready_and_never_rekeys(self):
        with tempfile.TemporaryDirectory() as directory:
            target = Path(directory) / 'settings.toml'
            script = Path(__file__).with_name('cutover') / 'init_settings.py'
            args = [sys.executable, script, target, 'firecrawl:3002', '127.0.0.1:18081']
            result = subprocess.run(args, capture_output=True, check=True)
            self.assertFalse(result.stdout or result.stderr)
            self.assertEqual(os.stat(target).st_mode & 0o777, 0o600)
            original = target.read_bytes()
            settings = tomllib.loads(original.decode())
            self.assertEqual(settings['outgoing']['keepalive_expiry'], 60.0)
            self.assertEqual(settings['search']['page_renderer_command'],
                             ['/usr/bin/python3', '/app/render.py'])
            mcp = settings['mcp']
            self.assertEqual(mcp['allowed_hosts'], args[-2:])
            agents = {agent['name']: agent for agent in mcp['agents']}
            self.assertEqual(set(agents), {'agent', 'reader', 'compat'})
            tokens = {mcp['auth_token']} | {a['token'] for a in agents.values()}
            self.assertEqual(len(tokens), 4)
            self.assertTrue(all(t.startswith('xyz_') and len(t) == 68 for t in tokens))
            self.assertFalse(agents['reader']['fetch'])
            self.assertEqual(set(agents['compat']['tools']), {
                'search', 'search_news', 'search_images', 'map_site', 'scrape_page', 'interact'})
            again = subprocess.run(args, capture_output=True)
            self.assertNotEqual(again.returncode, 0)
            self.assertTrue(target.read_bytes() == original)
