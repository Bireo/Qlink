import test from 'node:test';
import assert from 'node:assert/strict';
import { DirectoryRequestEpoch } from '../src/utils/directoryRequestEpoch.ts';

test('late responses cannot replace a newer directory or end its loading state', async () => {
  const gate = new DirectoryRequestEpoch();
  let releaseA, releaseB, displayed = '', loading = true;
  const resultA = new Promise(resolve => { releaseA = resolve; });
  const resultB = new Promise(resolve => { releaseB = resolve; });
  const load = async promise => {
    const request = gate.begin();
    try {
      const value = await promise;
      if (gate.isCurrent(request)) displayed = value;
    } finally {
      if (gate.isCurrent(request)) loading = false;
    }
  };
  const a = load(resultA), b = load(resultB);
  releaseA('old directory');
  await a;
  assert.equal(displayed, '');
  assert.equal(loading, true);
  releaseB('new directory');
  await b;
  assert.equal(displayed, 'new directory');
  assert.equal(loading, false);
});

test('device logout, offline and unmount invalidate in-flight responses', () => {
  const gate = new DirectoryRequestEpoch();
  const old = gate.begin();
  gate.invalidate();
  assert.equal(gate.isCurrent(old), false);
  const next = gate.begin();
  assert.equal(gate.isCurrent(next), true);
  assert.equal(gate.isCurrent(old), false);
});

test('completion refresh is valid only for the listing on which it started', () => {
  const gate = new DirectoryRequestEpoch();
  const listing = gate.begin();
  const mutation = gate.current();
  assert.equal(mutation, listing);
  gate.begin();
  assert.equal(gate.isCurrent(mutation), false);
});
