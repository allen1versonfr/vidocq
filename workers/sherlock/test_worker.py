import unittest
from types import SimpleNamespace
from unittest.mock import patch

import requests

from sherlock_project.result import QueryStatus

from worker import check_site, classify, instagram_check, instagram_outcome, request_timeout, search


def response(code, html="", location=None):
    result = requests.Response()
    result.status_code = code
    result.encoding = "utf-8"
    result._content = html.encode()
    if location:
        result.headers["Location"] = location
    return result


class ClassifyTests(unittest.TestCase):
    def test_non_success_responses_cannot_be_profile_matches(self):
        for code, outcome in [
            (403, "blocked"),
            (405, "unsupported_method"),
            (429, "rate_limited"),
            (503, "unavailable"),
            (404, "not_found"),
        ]:
            with self.subTest(code=code):
                self.assertEqual(classify(QueryStatus.CLAIMED, code), outcome)

    def test_transport_caps_and_timeout_classification(self):
        self.assertEqual(request_timeout(120), (5, 12))
        self.assertEqual(request_timeout(3), (3, 3))
        timed_out = {"GitHub": {
            "status": SimpleNamespace(status=QueryStatus.UNKNOWN, context="Timeout Error"),
            "http_status": "?", "url_user": "",
        }}
        with patch("worker.sherlock", return_value=timed_out) as sherlock:
            check, profile = check_site("example", "GitHub", {}, 120)
        self.assertEqual(sherlock.call_args.kwargs["timeout"], (5, 12))
        self.assertEqual(check["outcome"], "request_timeout")
        self.assertGreaterEqual(check["elapsed_seconds"], 0)
        self.assertIsNone(profile)

    def test_network_failure_and_confirmed_http_outcomes(self):
        self.assertEqual(classify(QueryStatus.UNKNOWN, "?"), "network_error")
        self.assertEqual(classify(QueryStatus.CLAIMED, 200), "match")
        self.assertEqual(classify(QueryStatus.AVAILABLE, 404), "not_found")
        self.assertEqual(classify(QueryStatus.WAF, 200), "blocked")


class InstagramTests(unittest.TestCase):
    def test_requires_profile_specific_evidence(self):
        html = """
            <meta property="og:url" content="https://www.instagram.com/example/">
            <meta property="og:title" content="Example (&#064;example)">
            <script type="application/json">{"profile_id":"12345"}</script>
        """
        self.assertEqual(instagram_outcome(response(200, html), "Example"), "match")
        self.assertEqual(instagram_outcome(response(200, html), "other"), "indeterminate")
        self.assertEqual(instagram_outcome(response(200, "<title>Instagram</title>"), "example"), "indeterminate")
        self.assertEqual(instagram_outcome(response(200, html.replace("www.instagram.com", "example.com")), "example"), "indeterminate")

    def test_no_login_or_challenge_redirect_is_followed(self):
        login = response(302, location="/accounts/login/?next=/example/")
        with patch("worker.requests.get", return_value=login) as getter:
            self.assertEqual(instagram_check("example", 120)[:2], ("blocked", 302))
        getter.assert_called_once_with("https://www.instagram.com/example/", timeout=(5, 12), allow_redirects=False)

    def test_instagram_is_removed_from_sherlocks_probe_list(self):
        request = {"usernames": ["example"], "platforms": [], "timeout_seconds": 120}
        github_result = {
            "GitHub": {
                "status": SimpleNamespace(status=QueryStatus.AVAILABLE),
                "http_status": 404,
                "url_user": "",
            }
        }
        with (
            patch("worker.instagram_check", return_value=("blocked", 403, "")) as direct,
            patch("worker.sherlock", return_value=github_result) as sherlock,
        ):
            result = search(request, {"Instagram": {}, "GitHub": {}})
        direct.assert_called_once_with("example", 120)
        self.assertEqual(sherlock.call_args.args[1], {"GitHub": {}})
        instagram = next(check for check in result["checks"] if check["platform"] == "Instagram")
        self.assertEqual(instagram["probe"], "instagram_public_page")
        self.assertEqual(result["unavailable"], 1)

    def test_blocked_and_missing_pages_are_distinct(self):
        self.assertEqual(instagram_outcome(response(403), "example"), "blocked")
        self.assertEqual(instagram_outcome(response(429), "example"), "rate_limited")
        self.assertEqual(instagram_outcome(response(404), "example"), "not_found")


if __name__ == "__main__":
    unittest.main()
