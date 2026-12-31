"""Small JVM/C/ELF fixtures for the Android JNI build check."""
import importlib.util
from pathlib import Path
import unittest

spec = importlib.util.spec_from_file_location("bindings", Path(__file__).with_name("check-android-jni.py"))
check = importlib.util.module_from_spec(spec)
spec.loader.exec_module(check)


class Signatures(unittest.TestCase):
    def test_release_variants_and_static_receiver(self):
        self.assertEqual(check.signature("(JJJ)Z", False),
                         ("jboolean", ("JNIEnv*", "jobject", "jlong", "jlong", "jlong")))
        self.assertEqual(check.signature("(Ljava/lang/String;[B[S[I[FLp/Listener;)V", True),
                         ("void", ("JNIEnv*", "jclass", "jstring", "jbyteArray", "jshortArray",
                                   "jintArray", "jfloatArray", "jobject")))

    def test_truncated_or_ambiguous_methods_fail(self):
        for desc in ["(J", "(Z)VV", "(J)VX", "(Lpkg/class)V", "([V)I", "J(J)Z"]:
            with self.assertRaises(ValueError):
                check.signature(desc, False)
        one = "  private final native int nativeQuery(long);\n    descriptor: (J)I\n"
        with self.assertRaisesRegex(ValueError, "overloaded"):
            check.native_methods(one + one)
        with self.assertRaisesRegex(ValueError, "missing Kotlin"):
            check.native_methods("")

    def test_extra_kotlin_method_cannot_be_omitted(self):
        expected = {"nativeNewCallback": check.signature("(JI)Z", False)}
        body = ("JNIEXPORT jboolean JNICALL " + check.PREFIX
                + "nativeNewCallback(JNIEnv *e, jobject instance,\n jlong handle, jint event) {}")
        self.assertFalse(check.check_types(expected, body))
        for changed in ["", "/*" + body + "*/", body + body, body.replace("jlong", "jint"),
                        body.replace("jboolean", "jint"), body.replace("jobject", "jclass"),
                        body.replace(", jint event", "")]:
            with self.assertRaises(ValueError):
                check.check_types(expected, changed)

    def test_compiled_method_list_includes_new_names(self):
        names = check.REQUIRED | {"nativeNewCallback"}
        listing = "".join(f"  private final native boolean {n}(long);\n    descriptor: (J)Z\n"
                          for n in names)
        methods = check.native_methods(listing)
        self.assertEqual(methods.keys(), names)
        self.assertEqual(methods["nativeNewCallback"], check.signature("(J)Z", False))

    def test_undefined_or_hidden_elf_reference_does_not_count(self):
        extra = {"nativeRetryStartupRelay": check.signature("(JJJ)Z", False)}
        def row(name):
            return " 22: 0001 88 FUNC GLOBAL DEFAULT 14 " + check.PREFIX + name + "\n"
        common = "".join(row(n) for n in check.COMPATIBILITY)
        target = row("nativeRetryStartupRelay")
        check.check_exports(extra, common + target)
        for bad in ["", target.replace("14 ", "UND "), target.replace("GLOBAL", "LOCAL"),
                    target.replace("DEFAULT", "HIDDEN"), target.replace("FUNC", "OBJECT"),
                    target.replace("Relay", "RelayLegacy")]:
            with self.assertRaises(ValueError):
                check.check_exports(extra, common + bad)
        with self.assertRaises(ValueError):
            check.check_exports(extra, target)


if __name__ == "__main__":
    unittest.main()
