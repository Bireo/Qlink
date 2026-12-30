import importlib.util
import unittest
from pathlib import Path

spec = importlib.util.spec_from_file_location(
    "run_qlink_offline_smoke",
    Path(__file__).with_name("run-qlink-offline-smoke.py"),
)
smoke = importlib.util.module_from_spec(spec)
spec.loader.exec_module(smoke)


def result(passed=3, failed=0, ignored=0, status="ok"):
    return f"test result: {status}. {passed} passed; {failed} failed; {ignored} ignored; 0 measured; 20 filtered out;"


class SmokeResultTests(unittest.TestCase):
    def test_valid(self):
        self.assertEqual(smoke.parse_result(0, result(), 3)["status"], "PASS")

    def test_fewer_selected(self):
        self.assertEqual(smoke.parse_result(0, result(0), 1)["status"], "INCOMPLETE")
        self.assertEqual(smoke.parse_result(0, result(2), 3)["status"], "INCOMPLETE")

    def test_ignored(self):
        self.assertEqual(smoke.parse_result(0, result(ignored=1), 3)["status"], "INCOMPLETE")

    def test_no_summary(self):
        self.assertEqual(smoke.parse_result(0, "started but no result", 1)["status"], "INCOMPLETE")

    def test_non_zero_process_and_failed_summary(self):
        self.assertEqual(smoke.parse_result(1, result(), 3)["status"], "FAIL")
        self.assertEqual(smoke.parse_result(0, result(failed=1), 3)["status"], "FAIL")
        self.assertEqual(smoke.parse_result(0, result(status="FAILED"), 3)["status"], "FAIL")


if __name__ == "__main__":
    unittest.main()