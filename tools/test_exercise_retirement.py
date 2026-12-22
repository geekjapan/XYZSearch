"""Offline checks of the disposable retirement rehearsal."""
from collections import Counter
import json
from pathlib import Path
import tempfile
import tomllib
import unittest
from unittest.mock import patch

from retirement_trial import exercise_roles, role_settings, verify_grants, verify_operations
from test_mcp_interop import HttpClient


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

    def test_roles_reject_other_credentials_and_close_even_on_nonlocal_results(self):
        roles = {name: dict(token=name, tools=['search'], fetch=name != 'reader')
                 for name in ('reader', 'compat', 'agent')}
        names = ['search', 'get_capabilities']
        search = dict(query='Python tutorial', search_mode='local_only', fallback_used=False,
                      results=[dict(source_family='local'), dict(source_family='local')])
        attempts = []
        closed = []

        def post(client, message, *, method, body):
            role = client.path.split('/')[2]
            headers = {'x-xyzsearch-backend': 'xyzsearch'}
            if message and message['method'] == 'initialize':
                attempts.append((role, client.token))
            if client.token is None:
                return 403, {}, ''
            if client.token != roles[role]['token']:
                return 401, headers, ''
            if method == 'DELETE':
                closed.append(client.session_id)
                return 202, headers, ''
            action = message.get('params', {}).get('name', message['method'])
            if action == 'notifications/initialized':
                return 202, headers, ''
            if action == 'initialize':
                client.session_id = role
            caps = dict(tools=names, direct_fetch=roles[role]['fetch'], index_write=False)
            replies = {'initialize': {}, 'tools/list': dict(tools=[dict(name=n) for n in names]),
                       'get_capabilities': dict(structuredContent=caps),
                       'search': dict(structuredContent=search)}
            reply = dict(jsonrpc='2.0', id=message['id'], result=replies[action])
            return 200, headers, json.dumps(reply)

        with patch.object(HttpClient, 'post', post):
            self.assertEqual(exercise_roles(0, roles), dict(roles=3, local_searches=3, sessions_closed=3,
                                                           wrong_role_denied=6, anonymous_denied=3))
            self.assertCountEqual(attempts, [(r, token) for r in roles for token in (*roles, None)])
            self.assertCountEqual(closed, roles)
            closed.clear()
            search['results'][1]['source_family'] = 'web'
            with self.assertRaises(AssertionError):
                exercise_roles(0, {'reader': roles['reader']})
            self.assertEqual(closed, ['reader'])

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

    def test_public_rehearsal_only_allows_extra_successful_job_polls(self):
        direct = Counter({
            ('firecrawl', 'search', 200, 'rollout_stage'): 2,
            ('xyzsearch', 'search', 200, 'translated'): 5,
            ('xyzsearch', 'search', 200, 'native'): 2,
            ('xyzsearch', 'search', 403, 'translated'): 1,
            ('xyzsearch', 'search', 403, 'native'): 1,
            ('none', 'search', 422, 'unknown_field'): 1,
            ('none', 'crawl', 409, 'legacy_only'): 1,
            ('none', 'search', 508, 'cycle'): 1,
            ('xyzsearch', 'scrape', 422, 'translated'): 1,
            ('xyzsearch', 'scrape', 200, 'translated'): 1,
            ('xyzsearch', 'scrape_v1', 200, 'translated'): 1,
            ('xyzsearch', 'map', 200, 'translated'): 1,
            ('xyzsearch', 'extract', 200, 'native'): 1,
            ('none', 'search', 503, 'not_ready'): 1,
            ('xyzsearch', 'search', 502, 'translated'): 1,
        })

        def native(action, status=200):
            return 'xyzsearch', action, status, 'native'

        def replay(events, *, public=True):
            lines = ('backend=%s route=%s status=%d ms=1 reason=%s' % event for event in events)
            return verify_operations(lines, direct, public=public)

        events = [*direct.elements(), native('scrape'),
                  native('crawl'), native('crawl_status'), native('batch'), native('batch_status'),
                  native('crawl'), native('batch'), native('crawl_status'), native('batch_status'),
                  native('crawl_status'), native('batch_status'),
                  native('browser'), native('interact_execute', 422), native('interact_close', 422),
                  native('interact_execute'), native('interact_execute'), native('interact_close'),
                  native('interact_execute', 422), native('interact'), native('browser_execute', 422),
                  native('agent'), native('mcp'), native('mcp', 202)] + [native('mcp')] * 6
        successes = dict(search=7, scrape=2, scrape_v1=1, map=1, extract=1, crawl=2, batch=2,
                         crawl_status=3, batch_status=3, browser=1, interact_execute=2,
                         interact_close=1, interact=1, agent=1, mcp=8)
        self.assertEqual(replay(events), successes)
        crawl_poll, batch_poll = native('crawl_status'), native('batch_status')
        self.assertEqual(replay(events + [crawl_poll]), dict(successes, crawl_status=4))
        self.assertEqual(replay(events + [batch_poll] * 2), dict(successes, batch_status=5))
        with self.assertRaises(ValueError):
            replay([*direct.elements(), crawl_poll], public=False)

        for event in sorted(set(events)):
            missing = events.copy()
            missing.remove(event)
            with self.subTest(missing=event), self.assertRaises(ValueError):
                replay(missing)
            if event not in (crawl_poll, batch_poll):
                with self.subTest(duplicate=event), self.assertRaises(ValueError):
                    replay(events + [event])
        for extra in [('firecrawl', 'search', 200, 'not_ready'),
                      ('none', 'mcp', 422, 'unsupported_locale'),
                      native('crawl_status', 502), native('batch_status', 202)]:
            with self.subTest(extra=extra), self.assertRaises(ValueError):
                replay(events + [extra])
        for original, changed in [(native('mcp', 202), native('mcp')),
                                  (native('scrape'), ('xyzsearch', 'scrape', 200, 'translated'))]:
            wrong = events.copy()
            wrong[wrong.index(original)] = changed
            with self.subTest(changed=changed), self.assertRaises(ValueError):
                replay(wrong)


if __name__ == '__main__':
    unittest.main()
