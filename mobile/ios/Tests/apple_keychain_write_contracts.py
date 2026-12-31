"""Source guard + optional Swift behavioral test. No Apple Keychain, accounts or network.

python3 -I -B mobile/ios/Tests/apple_keychain_write_contracts.py [--swift]
With --swift, feed the real saveString method to Swift using only an in-memory Security API.
Without --swift, verifies source wiring only. No test calls a production Keychain service.
"""
import argparse
from pathlib import Path
import re
import subprocess

SOURCE = Path(__file__).resolve().parents[1] / "QlinkViewer/Remote/RemoteSessionState.swift"

def method(src, marker):
    start = src.index(marker)
    pos = src.index("{", start)
    level = 1
    for end in range(pos + 1, len(src)):
        level += (src[end] == "{") - (src[end] == "}")
        if not level:
            return src[start:end + 1]
    raise ValueError(marker)

def inspect_source(src):
    fn = method(src, "static func saveString(")
    caller = method(src, "private func saveUnlockPasswordToKeychain(")
    migrator = method(src, "private func loadAndMigrateUnlockPassword(")
    flat = lambda s: " ".join(re.sub(r"//[^\n]*", "", s).split())
    f = flat(fn)
    rules = {
        "only explicit empty input uses delete": f.count("delete(") == 1 and
            "if value.isEmpty { delete(account: account) return true }" in f and "SecItemDelete" not in f,
        "absence required to add": "if updateStatus == errSecSuccess { return true } guard updateStatus == errSecItemNotFound else { return false } var addQuery = baseQuery" in f,
        "one scoped update and one add": f.count("SecItemUpdate(") == f.count("SecItemAdd(") == 1 and
            "kSecAttrService as String: service" in f and "kSecAttrAccount as String: account" in f,
        "legacy replacement conditional on success":
            "if QlinkKeychainStore.saveString(password, account: account) { defaults.removeObject(forKey: legacyKey) }" in flat(caller)
            and flat(caller).count("defaults.removeObject(") == 1,
        "legacy migration still gates cleanup":
            "if QlinkKeychainStore.saveString(legacyPlaintext, account: account) { defaults.removeObject(forKey: legacyKey) }" in flat(migrator),
    }
    for name, ok in rules.items():
        if not ok:
            raise AssertionError(name)
    print(f"static production-wiring guards: {len(rules)}/{len(rules)}")
    return fn

PREFIX = r"""
import Foundation
typealias CFDictionary = [String: Any]
let kSecClass = "class", kSecClassGenericPassword = "generic", kSecAttrService = "service"
let kSecAttrAccount = "account", kSecValueData = "data", kSecAttrAccessible = "access"
let kSecAttrAccessibleWhenUnlockedThisDeviceOnly = "unlocked-device"
let errSecSuccess = 0, errSecItemNotFound = -25300
var updateStatus = 0, addStatus = 0, events = [String](), old: Data?
let scope = "test-only"
func checkScope(_ q: CFDictionary) {
    precondition(q[kSecAttrAccount] as? String == scope && q[kSecAttrService] as? String == "in-memory")
}
func SecItemUpdate(_ q: CFDictionary, _ a: CFDictionary) -> Int {
    checkScope(q); events.append("update")
    if updateStatus == 0 { old = a[kSecValueData] as? Data }
    return updateStatus
}
func SecItemAdd(_ q: CFDictionary, _ result: UnsafeMutableRawPointer?) -> Int {
    checkScope(q); events.append("add")
    if addStatus == 0 { old = q[kSecValueData] as? Data }
    return addStatus
}
enum Store {
    static let service = "in-memory"
    static func delete(account: String) { precondition(account == scope); events.append("delete"); old = nil }
"""
SUFFIX = r"""
}
func check(_ value: String, _ u: Int, _ a: Int, _ previous: String?, _ expect: Bool,
           _ calls: [String], _ after: String?) {
    events = []; updateStatus = u; addStatus = a
    old = previous.map { Data($0.utf8) }
    let actual = Store.saveString(value, account: scope)
    precondition(actual == expect && events == calls && old == after.map { Data($0.utf8) })
}
check("B", 0, 99, "A", true, ["update"], "B")
check("B", errSecItemNotFound, 0, nil, true, ["update","add"], "B")
check("B", errSecItemNotFound, -25299, "A", false, ["update","add"], "A")
check("B", errSecItemNotFound, -25308, nil, false, ["update","add"], nil)
for status in [-25308, -34018, -50, -128, -26275] {
    check("B", status, 0, "A", false, ["update"], "A")
}
check("", -50, -50, "A", true, ["delete"], nil)
print("synthetic Swift interactions: 10/10; real Keychain not used")
"""

if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--swift", action="store_true")
    opt = parser.parse_args()
    fn = inspect_source(SOURCE.read_text(encoding="utf-8"))
    if opt.swift:
        subprocess.run(["swift", "-"], input=PREFIX + fn + SUFFIX, text=True, check=True)
    else:
        print("Swift runtime cases not executed (use --swift); not device validation.")
