import json
import unittest

from site_report import STATE, compare


def site(name, health):
    return {"name": name, "health": health, "reason": "because"}


def state(body):
    return json.loads(STATE.search(body)[1])


class SiteReport(unittest.TestCase):
    def run_days(self, *days):
        before, comments = {}, []
        for number, (day, health) in enumerate(days):
            sites = [site("One", health), site("Two", "works")]
            body, comment = compare(sites, before, day)
            before = state(body)
            comments.append(comment)
        return before, comments

    def test_one_bad_day_is_no_alarm(self):
        now, comments = self.run_days(("d1", "broken"), ("d2", "works"), ("d3", "broken"))
        self.assertEqual(comments, ["", "", ""])
        self.assertEqual(now, {"suspects": {"One": "d3"}, "broken": []})

    def test_testing_twice_on_one_day_is_no_alarm(self):
        self.assertEqual(self.run_days(("d1", "broken"), ("d1", "broken"))[1], ["", ""])

    def test_two_bad_days_are_reported_once_and_so_is_the_repair(self):
        days = [("d1", "broken"), ("d2", "broken"), ("d3", "broken"), ("d3", "broken"), ("d4", "works")]
        now, comments = self.run_days(*days)
        self.assertIn("Stopped working: **One**", comments[1])
        self.assertEqual(comments[2:4], ["", ""])
        self.assertIn("Working again: One", comments[4])
        self.assertEqual(now["broken"], [])

    def test_silence_neither_repairs_nor_breaks(self):
        now, comments = self.run_days(("d1", "broken"), ("d2", "no_answer"), ("d3", "broken"), ("d4", "no_answer"))
        self.assertEqual(comments[1], "")
        self.assertIn("Stopped working", comments[2])
        self.assertEqual(comments[3], "")
        self.assertEqual(now["broken"], ["One"])


if __name__ == "__main__":
    unittest.main()
