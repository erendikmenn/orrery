import assert from 'node:assert/strict';
import { test } from 'node:test';
import { assertAttributes } from '../assertions.mjs';

test('fractional timing survives JSON last-bit rounding', () => {
  assertAttributes({ ms: 909.979917 }, { ms: 909.9799169999999 });
  assert.throws(() => assertAttributes({ ms: 909.98 }, { ms: 909.9799169999999 }));
});
test('token counts, payloads and attribute sets remain exact', () => {
  assert.throws(() => assertAttributes({ tokens: 3 }, { tokens: 2 }));
  assert.throws(() => assertAttributes({ text: 'wrong' }, { text: 'right' }));
  assert.throws(() => assertAttributes({ tokens: 2, extra: true }, { tokens: 2 }));
});
