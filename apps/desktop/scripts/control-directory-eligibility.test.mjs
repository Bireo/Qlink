import test from 'node:test';
import assert from 'node:assert/strict';
import { controlDirectoryBlockReason as reason } from '../src/utils/controlDirectoryEligibility.ts';
test('mobile presence does not prove a control host', () => {
  assert.equal(reason({ online: true, host_online: false, allow_control: true }, true), 'host-not-ready');
  assert.equal(reason({ online: true, allow_control: true }, true), 'host-not-ready');
  assert.equal(reason({ online: true, host_online: true, allow_control: true }, true), null);
});
test('explicit user permission denial and offline status cannot be reported as controllable', () => {
  assert.equal(reason({ online: true, host_online: true, allow_control: false }, false), 'control-disabled');
  assert.equal(reason({ online: false, host_online: false, allow_control: true }, false), 'host-not-ready');
});
test('legacy desktop presence and unknown partner keep the original authenticated path', () => {
  assert.equal(reason({ online: true, allow_control: true }, false), null);
  assert.equal(reason(undefined, false), null);
});
