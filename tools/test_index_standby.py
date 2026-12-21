"""Fail closed on incomplete or stale replica bundles without touching the live release."""
import json
from pathlib import Path
import secrets
import sys
import tempfile
import time
import unittest
from unittest.mock import patch

import index_standby as replica
import index_release
import test_index_release as fixture


class Standby(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.addCleanup(self.tmp.cleanup)
        self.root = Path(self.tmp.name)
        self.primary = self.root / 'primary'
        self.private = self.root / 'replica'
        self.config = self.root / 'source.toml'
        self.secret = 'xyz_' + secrets.token_hex(32)
        self.cfg = ('[search]\nlocal_index_path="' + str(self.primary) + '"\n'
                    '[[mcp.agents]]\nname="reader"\ntoken="' + self.secret + '"\ntools=["search"]\n')
        self.config.write_text(self.cfg)
        self.config.chmod(0o600)
        self.bin = Path(BIN).with_name('xyzsearch')
        self.origin = 'http://127.0.0.1:38080'
        self.common = ['--indexer', BIN]
        candidate = self.root / 'candidate'
        candidate.mkdir()
        (candidate / 'sources.json').write_text('{"schema":1,"scopes":{}}')
        index_release.command(BIN, candidate / 'index', 'upsert-url', 'https://example.org/',
                              '--title', 'Manual', '--body', 'text', '--lang', 'en')
        with patch.object(index_release, 'measure', return_value=fixture.passing()):
            self.stamp = index_release.execute(['publish', *self.common, '--store', str(self.primary),
                '--candidate', str(candidate), '--expected-docs', '1', '--bootstrap'])['active']
        self.bundle = self.root / 'export'
        replica.execute(['init', '--target', str(self.private)])

    def export(self, code=200):
        with patch.object(index_release, 'wait_ready'), patch.object(replica, 'request',
                return_value=(code, dict(success=code == 200, fallbackUsed=False))):
            self.digest = replica.execute(['export', *self.common, '--source', str(self.primary),
                '--settings', str(self.config), '--reader', 'reader', '--origin', self.origin,
                '--bundle', str(self.bundle)])['grants_sha256']

    def sync(self):
        return replica.execute(['sync', *self.common, '--target', str(self.private),
                                '--bundle', str(self.bundle), '--expect', self.digest])

    def test_separate_credentials_and_corrupt_or_stale_sync(self):
        self.export()
        self.assertEqual(self.sync()['active'], self.stamp)
        grants = self.private / 'grants.json'
        original = grants.read_bytes()
        self.assertNotIn(self.secret.encode(), original)
        self.assertNotIn(self.secret, (self.private / 'reader.toml').read_text())
        self.assertEqual(len(json.loads(original)['readers']), 1)
        self.assertEqual(grants.stat().st_mode & 0o777, 0o600)
        for p in self.bundle.rglob('*'):
            if p.is_file():
                self.assertNotIn(self.secret.encode(), p.read_bytes())
        grant = self.bundle / 'grants.json'
        data = json.loads(grant.read_text())
        grant.write_text(json.dumps(dict(data, verified_at=int(time.time()) - 86401)))
        with self.assertRaises(ValueError):
            self.sync()
        original_digest = self.digest
        self.digest = index_release.sha(grant)
        with self.assertRaises(ValueError):
            self.sync()
        grant.write_text(json.dumps(data, sort_keys=True))
        self.digest = original_digest
        next(self.bundle.rglob('sources.json')).write_text('{}')
        with self.assertRaises(ValueError):
            self.sync()
        self.assertEqual(grants.read_bytes(), original)
        self.assertEqual(index_release.references(self.private / 'store'), (self.stamp, None))

    def test_rejects_linked_grants_and_roots(self):
        self.export()
        actual = self.bundle / 'grants.json'
        hidden = self.root / 'redirect'
        actual.rename(hidden)
        actual.symlink_to(hidden)
        with self.assertRaises(ValueError):
            self.sync()
        actual.unlink()
        hidden.rename(actual)
        self.bundle.rename(hidden)
        self.bundle.symlink_to(hidden)
        with self.assertRaises(ValueError):
            self.sync()
        self.assertFalse((self.private / 'grants.json').exists())

    def test_unverified_or_unnamed_reader_cannot_be_exported(self):
        with self.assertRaises(ValueError):
            self.export(401)
        self.config.write_text(self.cfg.replace('"search"', '"read_page"'))
        with self.assertRaises(ValueError):
            self.export()
        self.assertFalse(self.bundle.exists())


if __name__ == '__main__':
    BIN = str(Path(sys.argv.pop(1)).resolve())
    unittest.main()
else:
    BIN = 'rustxng-index'
