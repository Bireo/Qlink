"""Check Kotlin bytecode against the C JNI entry points and defined ELF exports."""
import argparse
from pathlib import Path
import re
import subprocess

CLASS = "io.qlink.viewer.QlinkNative"
PREFIX = "Java_" + CLASS.replace(".", "_") + "_"
PRIMITIVE = dict(Z="jboolean", B="jbyte", C="jchar", S="jshort", I="jint",
                 J="jlong", F="jfloat", D="jdouble")
SPECIAL = {"Ljava/lang/String;": "jstring", "Ljava/lang/Class;": "jclass",
           "Ljava/lang/Throwable;": "jthrowable"}
FIELD = re.compile(r"\[*(?:[ZBCSIJFD]|L[^;]+;)")
REQUIRED = {"nativeCreate", "nativeConnect", "nativeDestroy", "nativeConnectionEpoch",
            "nativeTransportAttempt", "nativeRetryStartupRelay", "nativeScopedOutput"}

# Keep the compatibility exports required by the release checks even if
# newer Kotlin callers use a scoped replacement.
COMPATIBILITY = frozenset("""
nativeConnectionEpoch nativePtyOpenWithTicket nativePtyCloseWithTicket nativePtyWriteWithTicket
nativePtyResizeWithTicket nativeDisconnectDesktop nativeTransportAttempt nativeScopedIdr
nativeScopedFallback nativeScopedOutput nativeScopedTiming nativeSubmitAssistCodeForTransport
nativePtyOpen nativePtyClose nativePtyWrite nativePtyResize nativeSubmitAssistCode
nativeDisconnect nativeToolsGeneration nativeFileListForToolsGeneration
nativeListDirPageForToolsGeneration nativeFileDownloadForToolsGeneration
nativeFileUploadForToolsGeneration nativeFilePauseForToolsGeneration
nativePortForwardStartForToolsGeneration nativePortForwardStopForToolsGeneration nativeFileList
nativeListDirPage nativeFileDownload nativeFileUpload nativeFilePause nativePortForwardStart
nativePortForwardStop nativeSendMicPcmForTransport nativeSetMicGenerationForTransport
nativeSendMicPcmForTransportGeneration
""".split())


def field_type(descriptor):
    if descriptor.startswith("["):
        el = PRIMITIVE.get(descriptor[1:])
        return el + "Array" if el else "jobjectArray"
    if descriptor.startswith("L"):
        return SPECIAL.get(descriptor, "jobject")
    return PRIMITIVE[descriptor]


def signature(descriptor, static):
    args, sep, result = descriptor[1:].partition(")")
    fields = FIELD.findall(args)
    if (not descriptor.startswith("(") or not sep or "".join(fields) != args
            or not (result == "V" or FIELD.fullmatch(result))):
        raise ValueError(f"invalid JVM descriptor {descriptor}")
    return ("void" if result == "V" else field_type(result),
            ("JNIEnv*", "jclass" if static else "jobject", *map(field_type, fields)))


def native_methods(listing):
    methods = {}
    lines = listing.splitlines()
    for i, line in enumerate(lines):
        if " native " not in line or "(" not in line:
            continue
        name = line.split("(", 1)[0].split()[-1]
        if not re.fullmatch(r"[a-zA-Z][a-zA-Z0-9]*", name) or name in methods:
            raise ValueError(f"overloaded or escaped JNI name requires explicit mapping: {name}")
        if i + 1 == len(lines) or not lines[i + 1].strip().startswith("descriptor:"):
            raise ValueError(f"missing JVM descriptor for {name}")
        descriptor = lines[i + 1].split(":", 1)[1].strip()
        methods[name] = signature(descriptor, "static" in line.split())
    if REQUIRED - methods.keys():
        raise ValueError(f"missing Kotlin bindings {sorted(REQUIRED - methods.keys())}")
    return methods


def c_methods(source):
    # These are ordinary short JNI names. Reject unsupported signatures instead
    # of dropping a parameter or silently passing with a smaller candidate set.
    source = re.sub(r"/\*.*?\*/|//[^\n]*", "", source, flags=re.S)
    pattern = r"JNIEXPORT\s+(\w+)\s+JNICALL\s+" + PREFIX + r"(\w+)\s*\(([^)]*)\)\s*\{"
    methods = {}
    for result, name, parameters in re.findall(pattern, source):
        if name in methods:
            raise ValueError(f"duplicate C definition for {name}")
        fields = []
        for arg in parameters.split(","):
            match = re.fullmatch(r"\s*(JNIEnv\s*\*|j\w+\b)\s*\w+\s*", arg)
            if not match:
                raise ValueError(f"unsupported parameter {name}({arg})")
            fields.append(re.sub(r"\s+", "", match[1]))
        methods[name] = result, tuple(fields)
    return methods


def check_types(methods, source):
    definitions = c_methods(source)
    for name, expected in methods.items():
        if definitions.get(name) != expected:
            raise ValueError(f"{name} expected {expected}, C has {definitions.get(name)}")
    return definitions.keys() - methods.keys()


def check_exports(methods, listing):
    defined = set()
    for raw in listing.splitlines():
        cols = raw.split()
        if (len(cols) >= 8 and cols[3:6] == ["FUNC", "GLOBAL", "DEFAULT"]
                and cols[6].isdecimal() and int(cols[6]) > 0 and cols[7].startswith(PREFIX)):
            defined.add(cols[7][len(PREFIX):])
    missing = sorted((methods.keys() | COMPATIBILITY) - defined)
    if missing:
        raise ValueError(f"JNI exports absent or undefined: {missing}")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("classes", type=Path, nargs="+", help="Kotlin class root per variant")
    parser.add_argument("--source", type=Path,
                        default=Path("mobile/android/app/src/main/cpp/qlink_jni.c"))
    parser.add_argument("--readelf", type=Path)
    parser.add_argument("--library", type=Path, action="append", default=[])
    args = parser.parse_args()
    if bool(args.library) != bool(args.readelf):
        parser.error("specify both --readelf and --library for binary verification")
    source = args.source.read_text(encoding="utf-8")
    for classes in args.classes:
        listing = subprocess.check_output(["javap", "-p", "-s", "-classpath", str(classes), CLASS],
                                          text=True, timeout=60)
        methods = native_methods(listing)
        legacy = check_types(methods, source)
        print(f"{classes.name} checked {len(methods)} native method signatures, "
              f"{len(legacy)} extra C entry points")
        for lib in args.library:
            symbols = subprocess.check_output([str(args.readelf), "--dyn-syms", "--wide", str(lib)],
                                              text=True, timeout=60)
            check_exports(methods, symbols)
            print(f"{lib.parent.name} {len(methods.keys() | COMPATIBILITY)} defined JNI exports verified")


if __name__ == "__main__":
    main()
