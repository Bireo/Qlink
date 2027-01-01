"""Offline checks for the paired C1 result parser and timing summaries."""
import json
from pathlib import Path
import runpy
import unittest

C1 = runpy.run_path(str(Path(__file__).with_name("compare-concurrent-media.py")))


def row(case, p95=200, size=1024):
    return dict(direction=case, eligible=10, sent=12, complete=10, missing_frames=0,
                over_100ms_or_missing=0, frame_p50_us=100, frame_p95_us=p95,
                frame_p99_us=400, queue_p95_ms=3, bytes=size, bulk_kbps=size * 8, bulk_ms=1)


def output(*rows):
    return "".join("C1_RECEIPTS " + json.dumps(record) + "\n" for record in rows) + (
        "test result: ok. 2 passed;")


class ComparisonTests(unittest.TestCase):
    def test_missing_and_slow_frames_are_distinct(self):
        rows = [row(case) for case in C1["BUDGET"]]
        rows[0].update(complete=9, missing_frames=1, over_100ms_or_missing=2)
        run = C1["parse"](output(*rows), 0)
        value = C1["summary"]([{"base": run, "new": run}])["new"]["upload_wan"]
        self.assertEqual((value["missing_frames"], value["over_100ms_or_missing"]), (1, 2))

    def test_impossible_receipts_and_false_success_fail(self):
        rows = [row(case) for case in C1["BUDGET"]]
        for change in ({"complete": 8}, {"missing_frames": 2}, {"bulk_ms": 2},
                       {"queue_p95_ms": float("nan")}, {"frame_p95_us": 500}):
            with self.subTest(change=change), self.assertRaises(ValueError):
                C1["parse"](output({**rows[0], **change}, *rows[1:]), 0)
        for invalid in (rows[:-1], rows + rows[:1]):
            with self.assertRaises(ValueError):
                C1["parse"](output(*invalid), 0)

    def test_measured_failed_runs_remain_paired_and_absent_routes_stay_absent(self):
        a = C1["parse"](output(row("upload_lan", 300)), 1)
        b = C1["parse"](output(row("upload_lan", 150)), 1)
        pairs = [{"base": a, "new": b}] * 3
        self.assertEqual(C1["summary"](pairs)["base"]["passed_both_tests"], 0)
        stats = C1["paired_changes"](pairs)
        self.assertEqual(stats["upload_wan"], {"matched_pairs": 0})
        self.assertEqual(stats["upload_lan"]["frame_p95_us"]["ci95_pct"], [-50, -50])

    def test_different_file_sizes_are_not_comparable(self):
        a = C1["parse"](output(row("upload_lan")), 1)
        b = C1["parse"](output(row("upload_lan", size=512)), 1)
        with self.assertRaises(ValueError):
            C1["paired_changes"]([{"base": a, "new": b}])


if __name__ == "__main__":
    unittest.main()
