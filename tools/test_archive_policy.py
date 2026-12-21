"""Offline archive preflight fixtures shared with the crawler in src/robots.rs."""
import unittest

if __package__:
    from .archive_policy import Robots
else:
    from archive_policy import Robots


class ArchivePolicy(unittest.TestCase):
    def test_download_wildcard_spans_path_segments(self):
        rules = Robots('User-agent: *\nDisallow: /*/*/download/*')
        path = '/owner/repo/releases/download/version/page.tar.gz'
        self.assertFalse(rules.allowed(path))
        self.assertFalse(rules.allowed('https://example.org' + path))
        self.assertTrue(rules.allowed('/owner/repo/releases/tag/version'))

    def test_longest_pattern_wins_and_allow_breaks_ties(self):
        rules = Robots('User-agent: *\nDisallow: /docs/\nAllow: /docs/public/\n'
                       'Disallow: /docs/public/draft\nDisallow: /tie\nAllow: /tie')
        self.assertFalse(rules.allowed('/docs/private'))
        self.assertTrue(rules.allowed('/docs/public/page'))
        self.assertFalse(rules.allowed('/docs/public/draft'))
        self.assertTrue(rules.allowed('/tie'))

    def test_merge_only_the_most_specific_groups_and_honor_the_longest_wait(self):
        text = ('User-agent: *\nDisallow: /other\nCrawl-delay: 99\n'
                'User-agent: xyz\nDisallow: /\n'
                'User-agent: XYZSearch\nUser-agent: Another\nDisallow: /one\nCrawl-delay: 2.5\n'
                'User-agent: xyzsearch\nDisallow: /two\nCrawl-delay: 1\n'
                'User-agent: *\nDisallow: /wildcard')
        rules = Robots(text)
        self.assertFalse(rules.allowed('/one'))
        self.assertFalse(rules.allowed('/two'))
        self.assertTrue(rules.allowed('/other'))
        self.assertEqual(rules.delay, 2.5)
        other = Robots(text, 'AnotherBot')
        self.assertFalse(other.allowed('/one'))
        self.assertTrue(other.allowed('/two'))
        wildcard = Robots(text, 'Archive')
        self.assertFalse(wildcard.allowed('/other'))
        self.assertFalse(wildcard.allowed('/wildcard'))
        self.assertEqual(wildcard.delay, 99)

    def test_anchors_include_queries_but_ignore_fragments(self):
        rules = Robots('User-agent: *\nDisallow: /*.pdf$\nDisallow: /search?*q=\n'
                       'Disallow: /private/*$\nDisallow: /fixed$')
        self.assertFalse(rules.allowed('https://example.org/a.pdf.pdf#page'))
        self.assertTrue(rules.allowed('/a.pdf?download'))
        self.assertFalse(rules.allowed('/search?lang=en&q=x'))
        self.assertTrue(rules.allowed('/search#?q=x'))
        self.assertFalse(rules.allowed('/private/child/grandchild?x=1'))
        self.assertFalse(rules.allowed('/fixed'))
        self.assertTrue(rules.allowed('/fixed/child'))

    def test_normalize_utf8_and_only_decode_unreserved_octets(self):
        rules = Robots('\ufeff# コメント\nUSER-AGENT: * # 全員\nDisallow: /内部/\n'
                       'Disallow: /%73ecret/\nDisallow: /a%2fb\nDisallow: /x%2Ay')
        for path in ['/%e5%86%85%e9%83%a8/p', '/内部/p', '/secret/p', '/%73ecret/p', '/a%2Fb', '/x%2ay']:
            with self.subTest(path=path):
                self.assertFalse(rules.allowed(path))
        self.assertTrue(rules.allowed('/a/b'))
        self.assertTrue(rules.allowed('/xay'))

    def test_many_wildcards_and_literal_regex_characters(self):
        pattern = '/*a' + '*a' * 1000 + '*z$'
        rules = Robots('User-agent: *\nDisallow: ' + pattern + '\nDisallow: /a.b$')
        self.assertTrue(rules.allowed('/' + 'a' * 2000))
        self.assertFalse(rules.allowed('/' + 'a' * 2000 + 'z'))
        self.assertTrue(rules.allowed('/axb'))

    def test_unsafe_or_ambiguous_targets_are_never_allowed(self):
        rules = Robots('User-agent: *\nAllow: /')
        for url in ['', None, 'no-scheme', '//host/p', 'https:///p', 'http://[', 'file:///p',
                    'https://user@example.org/p', 'https://host:99999/p', 'https://bad..host/p',
                    'https://%00host/p', 'https://[::1]junk/p', '/%zz', '/%2e%2E/private',
                    'https://123.123.123.256/', '/bad path', '/missing\n', '/a\\b', '/\ud800',
                    '/a\x80b', '/#\ud800', '/illegal"quote']:
            with self.subTest(url=url):
                self.assertFalse(rules.allowed(url))
        self.assertTrue(rules.allowed('https://example.org:8443'))
        self.assertTrue(rules.allowed('http://[::1]/file'))

    def test_valid_policy_without_restrictions(self):
        for text in ['\ufeff# Documentation site\r\n  # No restrictions\n', 'User-agent: *\nDisallow:',
                     'Sitemap: https://example.org/sitemap.xml']:
            with self.subTest(text=text):
                rules = Robots(text)
                self.assertTrue(rules.allowed('/'))
                self.assertEqual(rules.delay, 0.0)

    def test_uncertain_or_incomplete_policy_denies(self):
        for text in [None, '', '\ufeff   \n', 'Access denied', 'Error: forbidden', 'Disallow: /',
                     '<html>\nUser-agent: *\n</html>', 'User-agent: *\nDisallow /',
                     'User-agent: *\x00', '# Comment\x07', 'User-agent: *\nDisallow: /\ud800',
                     'Sitemap: failed', 'User-agent: *\nDisallow: malformed',
                     'User-agent: *\n#' + 'あ' * 180_000]:
            with self.subTest(text=repr(text)[:40]):
                self.assertFalse(Robots(text).allowed('/archive'))


if __name__ == '__main__':
    unittest.main()
