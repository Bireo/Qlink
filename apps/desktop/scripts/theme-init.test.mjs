import { strict as assert } from "node:assert";
import { readFileSync } from "node:fs";
import test from "node:test";
import { runInNewContext } from "node:vm";

const script = readFileSync(new URL("../public/theme-init.js", import.meta.url), "utf8");

function initialize({ search = "", systemDark = true, raw = null, unavailable = false }) {
  const reads = [], writes = [], attrs = {}, style = {};
  const localStorage = {
    getItem(key) {
      reads.push(key);
      if (unavailable) throw new Error("synthetic unavailable storage");
      return raw;
    },
    setItem(...args) { writes.push(args); },
    removeItem(...args) { writes.push(args); },
    clear() { writes.push([]); },
  };
  runInNewContext(script, {
    window: { location: { search }, matchMedia: () => ({ matches: systemDark }) },
    document: { documentElement: { style, setAttribute: (key, value) => { attrs[key] = value; } } },
    localStorage,
  });
  assert.deepEqual(reads, ["qlink_prefs_v5"]);
  assert.deepEqual(writes, []);
  return { attrs, background: style.background };
}

for (const [label, options, theme] of [
  ["absent preference follows dark system", {}, "dark"],
  ["absent preference follows light system", { systemDark: false }, "light"],
  ["saved light theme overrides dark system", { raw: '{"theme":"light"}' }, "light"],
  ["saved dark theme overrides light system", { raw: '{"theme":"dark"}', systemDark: false }, "dark"],
  ["invalid JSON falls back to system", { raw: "{" }, "dark"],
  ["unavailable storage falls back to system", { unavailable: true, systemDark: false }, "light"],
]) {
  test(label, () => {
    assert.deepEqual(initialize(options), {
      attrs: { "data-theme": theme },
      background: theme === "dark" ? "#14161b" : "#f5f6f8",
    });
  });
}

for (const [label, options] of [
  ["intact preference", { raw: '{"theme":"dark"}' }],
  ["malformed preference", { raw: "{" }],
  ["unavailable preference", { unavailable: true }],
]) {
  test(`updater preserves explicit theme and transparent background: ${label}`, () => {
    assert.deepEqual(initialize({ ...options, search: "?mode=updater&theme=light" }), {
      attrs: { "data-theme": "light", "data-window": "updater" },
      background: "transparent",
    });
  });
}
