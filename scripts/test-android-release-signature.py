import importlib.util
import unittest
from pathlib import Path

spec = importlib.util.spec_from_file_location(
    "verify_android_release_signature",
    Path(__file__).with_name("verify-android-release-signature.py"),
)
gate = importlib.util.module_from_spec(spec)
spec.loader.exec_module(gate)
PIN = "cd" * 32


def report(pin=PIN, count=1, modern=True):
    return (
        f"Verified using v1 scheme (JAR signing): true\n"
        f"Verified using v2 scheme (APK Signature Scheme v2): {str(modern).lower()}\n"
        f"Number of signers: {count}\n"
        f"Signer #1 certificate SHA-256 digest: {pin}\n"
        f"Signer #1 certificate SHA-1 digest: {'ab' * 20}\n"
    )


class SigningGateTests(unittest.TestCase):
    def valid_env(self):
        return {
            "QLINK_ANDROID_RELEASE_CERT_SHA256": PIN,
            "ANDROID_KEYSTORE_B64": "dummy-test-value",
            "QLINK_ANDROID_KEYSTORE_PASSWORD": "dummy-test-value",
            "QLINK_ANDROID_KEY_ALIAS": "dummy-test-value",
        }

    def test_complete_preflight(self):
        gate.verify_preflight(self.valid_env())

    def test_missing_production_inputs(self):
        for key in self.valid_env():
            with self.subTest(key=key), self.assertRaises(gate.SigningGateError):
                gate.verify_preflight({k: v for k, v in self.valid_env().items() if k != key})

    def test_malformed_expected_pin(self):
        for value in (None, "", "zz" * 32, "ab" * 31, "aa::bb"):
            with self.subTest(value=value), self.assertRaises(gate.SigningGateError):
                gate.verify_apksigner_report(report(), value)

    def test_match_case_and_colons(self):
        gate.verify_apksigner_report(report(), PIN)
        gate.verify_apksigner_report(report(PIN.upper()), ":".join(["CD"] * 32))

    def test_wrong_signer(self):
        with self.assertRaises(gate.SigningGateError):
            gate.verify_apksigner_report(report("ab" * 32), PIN)

    def test_no_or_multiple_signers(self):
        for count in (0, 2):
            with self.subTest(count=count), self.assertRaises(gate.SigningGateError):
                gate.verify_apksigner_report(report(count=count), PIN)
        with self.assertRaises(gate.SigningGateError):
            gate.verify_apksigner_report(report() + f"Signer #2 certificate SHA-256 digest: {PIN}\n", PIN)
        with self.assertRaises(gate.SigningGateError):
            gate.verify_apksigner_report(report().replace("Signer #1 certificate SHA-256 digest", "Unexpected digest"), PIN)

    def test_v1_only_is_blocked(self):
        with self.assertRaises(gate.SigningGateError):
            gate.verify_apksigner_report(report(modern=False), PIN)

    def test_v3_only_is_accepted(self):
        gate.verify_apksigner_report(
            report(modern=False) + "Verified using v3 scheme (APK Signature Scheme v3): true\n", PIN
        )


if __name__ == "__main__":
    unittest.main()