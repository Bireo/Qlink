import test from "node:test";
import assert from "node:assert/strict";
import { legacyReleaseRedirect } from "../src/release-redirect.ts";

const root = "https://github.com/Bireo/Qlink/releases/";
const address = (path) => new URL(path, "https://example.invalid");

for (const method of ["GET", "HEAD"]) {
  test(`${method} old metadata URLs redirect directly without a response body`, () => {
    for (const prefix of ["/api/update/", "/api/qlink/update/"]) {
      for (const endpoint of ["latest", "dev", "altstore-source.json"]) {
        const result = legacyReleaseRedirect(method, address(prefix + endpoint + "?legacy=1"));
        const file = endpoint === "altstore-source.json" ? endpoint : "update-manifest.json";
        assert.equal(result.status, 302);
        assert.equal(result.headers.get("Location"), root + "latest/download/" + file);
        assert.equal(result.body, null);
      }
    }
  });

  test(`${method} old tagged download links preserve version and filename`, () => {
    for (const asset of ["Qlink-2.3.2.exe", "Qlink-macOS-2.3.2.dmg", "Qlink-iOS-2.3.2.ipa", "Qlink-2.3.2.apk"]) {
      const path = "v2.3.2/" + asset;
      const result = legacyReleaseRedirect(method, address("/api/qlink/dl/" + path + "?legacy=1"));
      assert.equal(result.status, 302);
      assert.equal(result.headers.get("Location"), root + "download/" + path);
      assert.equal(result.body, null);
    }
  });
}

test("unrelated API traffic is left alone", () => {
  assert.equal(legacyReleaseRedirect("GET", address("/health")), null);
  assert.equal(legacyReleaseRedirect("POST", address("/api/update/latest")), null);
});
