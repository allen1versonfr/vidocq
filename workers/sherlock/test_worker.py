import unittest

from sherlock_project.result import QueryStatus

from worker import classify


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

    def test_network_failure_and_confirmed_http_outcomes(self):
        self.assertEqual(classify(QueryStatus.UNKNOWN, "?"), "network_error")
        self.assertEqual(classify(QueryStatus.CLAIMED, 200), "match")
        self.assertEqual(classify(QueryStatus.AVAILABLE, 404), "not_found")
        self.assertEqual(classify(QueryStatus.WAF, 200), "blocked")


if __name__ == "__main__":
    unittest.main()
