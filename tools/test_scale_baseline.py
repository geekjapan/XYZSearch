"""Attribution of the two retained bilingual public examples."""

import json
import unittest
from pathlib import Path
from tempfile import TemporaryDirectory

from scale_credits import sha


class TestReference(unittest.TestCase):
    def test_article_revision_is_derived_from_the_matching_saved_public_response(self):
        from scale_baseline import reference

        with TemporaryDirectory() as d:
            folder = Path(d)
            page = {
                'url': 'https://en.wikipedia.org/wiki/Information_retrieval',
                'lang': 'en',
                'title': 'Information retrieval',
                'body': 'fixture',
            }
            path = folder / '5.html'
            path.write_text('{"wgRevisionId":42} https://creativecommons.org/licenses/by-sa/4.0/deed.en')
            meta = {'file': path.name, 'url': page['url'], 'sha256': sha(path)}
            item = reference(page, folder, meta)
            self.assertEqual(item['revision'], '42')
            self.assertIn('oldid=42', item['credit_url'])
            self.assertNotIn('fixture', json.dumps(item))
            for wrong in [dict(meta, file='../5.html'), dict(meta, url='https://other.test/')]:
                with self.assertRaises(ValueError):
                    reference(page, folder, wrong)
            path.write_text('{"wgRevisionId":39}')
            for wrong in (meta, dict(meta, sha256=sha(path))):
                with self.assertRaises(ValueError):
                    reference(page, folder, wrong)


if __name__ == '__main__':
    unittest.main()
