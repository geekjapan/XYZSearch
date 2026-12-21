"""Check the live smoke test's preflight without contacting either server."""
import unittest
from unittest.mock import patch

import test_browser_backend as browser


class DemoPolicy(unittest.TestCase):
    def setUp(self):
        connection = patch.object(browser.http.client, "HTTPSConnection")
        self.client = connection.start().return_value
        self.addCleanup(connection.stop)
        self.response = self.client.getresponse.return_value

    def test_unverified_policy_never_reaches_the_capture_service(self):
        for status, headers, body in [
            (200, {"cf-mitigated": "Challenge"}, b"User-agent: *\nAllow: /"),
            (200, {}, b"<html><main>Waiting</main></html>"),
            (200, {}, b"Sign in to continue"),
            (200, {}, b"User-agent: *\nDisallow: /"),
            (200, {}, b"Crawl-delay: 7"),
            (200, {"Content-Range": "bytes 0-9/100"}, b"User-agent"),
            (200, {}, b"x" * (500 * 1024 + 1)),
            (429, {}, b""),
            (503, {}, b""),
        ]:
            with self.subTest(status=status, body=body[:30]), patch.object(
                browser.urllib.request, "urlopen"
            ) as send:
                self.response.status = status
                self.response.getheader.side_effect = headers.get
                self.response.read.return_value = body
                with self.assertRaises(RuntimeError):
                    browser.call("create", url=browser.DEMO)
                send.assert_not_called()

    def test_empty_or_unrestricted_policy_allows_the_fixed_demo(self):
        for status, body in [
            (200, b"\xef\xbb\xbf# comment\nUser-agent: *\nAllow: /\nDisallow:"),
            (200, b""),
            (204, b""),
            (404, b"<html>Missing</html>"),
            (410, b""),
        ]:
            with self.subTest(status=status):
                self.response.status = status
                self.response.getheader.return_value = None
                self.response.read.return_value = body
                policy = browser.demo_policy()
                self.assertEqual(policy["origin"], "https://demo.playwright.dev")
                self.assertEqual(policy["rules"], [])


if __name__ == "__main__":
    unittest.main()
