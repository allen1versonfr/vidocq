import unittest
from concurrent.futures import Future
from pathlib import Path
from types import SimpleNamespace
from unittest.mock import patch

import requests

import sherlock_project
from sherlock_project.result import QueryStatus
from sherlock_project.sites import SitesInformation

from worker import REMOVED, check_site, classify, instagram_check, instagram_outcome, profile_redirect_outcome, request_timeout, search, execute


def response(code, html="", location=None):
    result = requests.Response()
    result.status_code = code
    result.encoding = "utf-8"
    result._content = html.encode()
    if location:
        result.headers["Location"] = location
    return result


class ClassifyTests(unittest.TestCase):
    def test_redirect_destination_must_preserve_profile_identity(self):
        initial = response(302)
        initial.url = "https://www.example.invalid/example"
        redirected = response(200)
        redirected.history = [initial]
        for url, expected in [
            ("https://example.invalid/", "indeterminate"),
            ("https://example.invalid/login?next=example", "blocked"),
            ("https://example.invalid/example/", "match"),
            ("https://example.invalid/users/example", "match"),
            ("https://other.invalid/example", "indeterminate"),
            ("https://example.invalid/users/example2", "indeterminate"),
        ]:
            redirected.url = url
            with self.subTest(url=url):
                self.assertEqual(profile_redirect_outcome(redirected, "example"), expected)

    def test_completed_redirect_is_downgraded_in_search_result(self):
        initial = response(302)
        initial.url = "https://example.invalid/example"
        redirected = response(200)
        redirected.url = "https://example.invalid/"
        redirected.history = [initial]

        def probe(username, sites, *_args, **_kwargs):
            future = Future()
            future.set_result(redirected)
            sites["Fixture"]["request_future"] = future
            return {"Fixture": {"status": SimpleNamespace(status=QueryStatus.CLAIMED),
                                "http_status": 200, "url_user": initial.url}}

        with patch("worker.sherlock", side_effect=probe):
            check, profile = check_site("example", "Fixture", {}, 10)
        self.assertEqual(check["outcome"], "indeterminate")
        self.assertIsNone(profile)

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

    def test_removed_sites_are_real_names_and_stay_away(self):
        catalog = Path(sherlock_project.__file__).parent / "resources" / "data.json"
        known = {site.name for site in SitesInformation(str(catalog), honor_exclusions=False)}
        self.assertEqual(REMOVED - known, set())
        offered = set(execute({"health": True})["platforms"])
        self.assertEqual(offered & REMOVED, set())
        self.assertTrue({"GitHub", "GitLab", "Instagram"} <= offered)

    def test_adult_sites_are_not_left_out(self):
        catalog = Path(sherlock_project.__file__).parent / "resources" / "data.json"
        adult = {site.name for site in SitesInformation(str(catalog), honor_exclusions=False) if site.is_nsfw}
        self.assertTrue(adult)
        self.assertEqual(adult - set(execute({"health": True})["platforms"]), set())

    def test_blocked_and_missing_pages_are_distinct(self):
        self.assertEqual(instagram_outcome(response(403), "example"), "blocked")
        self.assertEqual(instagram_outcome(response(429), "example"), "rate_limited")
        self.assertEqual(instagram_outcome(response(404), "example"), "not_found")


if __name__ == "__main__":
    unittest.main()
