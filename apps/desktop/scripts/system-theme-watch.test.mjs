import test from 'node:test';
import assert from 'node:assert/strict';
import { watchSystemTheme } from '../src/utils/systemThemeWatch.ts';

function deferred() {
  let resolve, reject;
  const promise = new Promise((yes, no) => { resolve = yes; reject = no; });
  return { promise, resolve, reject };
}
const settle = () => new Promise(resolve => setImmediate(resolve));

function fixture(systemDark = false, hasMedia = true) {
  const windowEvents = new Map(), mediaEvents = new Map(), values = [], reads = [];
  const registered = deferred();
  let native, removals = 0;
  const target = events => ({
    addEventListener: (name, cb) => events.set(name, cb),
    removeEventListener: (name, cb) => { if (events.get(name) === cb) events.delete(name); },
  });
  const media = { ...target(mediaEvents), matches: systemDark };
  const stop = watchSystemTheme({
    window: { ...target(windowEvents), matchMedia: hasMedia ? () => media : undefined },
    readNative: () => { const r = deferred(); reads.push(r); return r.promise; },
    listenNative: cb => { native = cb; return registered.promise; },
    setDark: dark => values.push(dark),
  });
  return {
    stop, values, reads, windowEvents, mediaEvents,
    native: v => native(v), focus: () => windowEvents.get('focus')?.(),
    change: v => { media.matches = v; mediaEvents.get('change')?.({ matches: v }); },
    completeRegistration: () => registered.resolve(() => { removals++; }),
    get removals() { return removals; },
  };
}

test('initial native reading is preferred over browser theme', async () => {
  const f = fixture(false); f.reads[0].resolve(true); await settle();
  assert.deepEqual(f.values, [true]);
});
test('native error falls back to media when available', async () => {
  const f = fixture(true); f.reads[0].reject(Error()); await settle();
  assert.deepEqual(f.values, [true]);
});
test('no browser theme leaves previous value untouched after native error', async () => {
  const f = fixture(false, false); f.reads[0].reject(Error()); await settle();
  assert.deepEqual(f.values, []);
});
test('old focus read cannot overwrite newer reading', async () => {
  const f = fixture(); f.focus(); f.reads[1].resolve(true); await settle();
  f.reads[0].resolve(false); await settle(); assert.deepEqual(f.values, [true]);
});
test('a native theme notification supersedes an outstanding native read', async () => {
  const f = fixture(); f.native(true); f.reads[0].resolve(false); await settle();
  assert.deepEqual(f.values, [true]);
});
test('a newer native notification suppresses stale media fallback', async () => {
  const f = fixture(); f.change(false); f.native(true); f.reads[1].reject(Error()); await settle();
  assert.deepEqual(f.values, [true]);
});
test('late registration after cleanup is released, stale callbacks cannot publish', async () => {
  const f = fixture(); f.stop(); f.completeRegistration(); await settle();
  f.reads[0].resolve(true); f.native(true); await settle();
  assert.equal(f.removals, 1); assert.deepEqual(f.values, []);
  assert.equal(f.windowEvents.size + f.mediaEvents.size, 0);
});
test('completed registration is released once and neither event listener remains', async () => {
  const f = fixture(); f.completeRegistration(); await settle(); f.stop();
  assert.equal(f.removals, 1); assert.equal(f.windowEvents.size + f.mediaEvents.size, 0);
});
