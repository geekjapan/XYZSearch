"""Offline checks of the disposable retirement rehearsal."""
from collections import Counter
from pathlib import Path
import tempfile
import tomllib
import unittest

from retirement_trial import role_settings, verify_grants, verify_operations


class RehearsalTests(unittest.TestCase):
    def test_template_roles_use_fresh_tokens_and_local_search(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)

            def generate(name):
                settings = root/name
                roles = role_settings(settings, '127.0.0.1:12345', root/'index')
                config = tomllib.loads(settings.read_text())
                self.assertEqual(settings.stat().st_mode & 0o077, 0)
                self.assertEqual(config['mcp']['allowed_hosts'], ['127.0.0.1:12345'])
                self.assertEqual(config['search']['mode'], 'local_only')
                self.assertEqual(config['search']['local_index_path'], str(root/'index'))
                self.assertEqual({role: (len(r['tools']), r['fetch'], r.get('index', False))
                                  for role, r in roles.items()},
                                 {'reader': (3, False, False), 'compat': (6, True, False),
                                  'agent': (22, True, False)})
                tokens = {r['token'] for r in config['mcp']['agents']}
                tokens.add(config['mcp']['auth_token'])
                self.assertEqual(len(tokens), 4)
                self.assertTrue(all(roles[r['name']]['token'] == r['token']
                                    for r in config['mcp']['agents']))
                return tokens

            self.assertTrue(generate('first.toml').isdisjoint(generate('second.toml')))

    def test_both_discovery_and_permissions_must_match_the_role(self):
        role = dict(tools=['search'], fetch=False)
        tools = [{'name': 'get_capabilities'}, {'name': 'search'}]
        caps = dict(tools=['search', 'get_capabilities'], direct_fetch=False, index_write=False)
        verify_grants(role, tools, caps)
        for names, permissions in [(tools[:-1], caps),
                                   (tools + [{'name': 'scrape_page'}], caps),
                                   (tools, dict(caps, tools=['search'])),
                                   (tools + tools[:1], caps),
                                   (tools, dict(caps, tools=['search', 'get_capabilities', 'extra'])),
                                   (tools, dict(caps, direct_fetch=True)),
                                   (tools, dict(caps, index_write=True))]:
            with self.subTest(names=names, permissions=permissions), self.assertRaises(ValueError):
                verify_grants(role, names, permissions)

    def test_operation_evidence_must_match_the_requests(self):
        lines = [
            'backend=xyzsearch route=search status=200 ms=2 reason=native',
            'backend=none route=search status=508 ms=0 reason=cycle',
            'backend=firecrawl route=search status=200 ms=1 reason=rollout_stage',
        ]
        expected = Counter({('xyzsearch', 'search', 200, 'native'): 1,
                            ('none', 'search', 508, 'cycle'): 1,
                            ('firecrawl', 'search', 200, 'rollout_stage'): 1})
        self.assertEqual(verify_operations(lines, expected), {'search': 1})
        for bad in [lines[:1] + lines[2:], lines + lines[:1]]:
            with self.assertRaises(ValueError):
                verify_operations(bad, expected)
        for old, new in [('reason=native', 'reason=blocked'), (' reason=native', ''),
                         ('508', '200'), ('cycle', 'not_ready'), ('rollout_stage', 'invalid')]:
            with self.subTest(old=old, new=new), self.assertRaises(ValueError):
                verify_operations([row.replace(old, new) for row in lines], expected)


if __name__ == '__main__':
    unittest.main()
