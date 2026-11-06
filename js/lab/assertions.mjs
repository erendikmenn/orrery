import assert from 'node:assert/strict';

// OTLP doubles pass through Rust/JSON encoders with different last-bit rounding.
// Only fractional attributes get this tolerance; integer token counts stay exact.
export function assertAttributes(actual, expected) {
  assert.deepEqual(Object.keys(actual).sort(), Object.keys(expected).sort());
  for (const [key, value] of Object.entries(expected)) {
    if (typeof value === 'number' && !Number.isInteger(value)) {
      assert.ok(Number.isFinite(actual[key]) && Math.abs(actual[key] - value) <=
        4 * Number.EPSILON * Math.max(1, Math.abs(value)), key);
    } else {
      assert.deepEqual(actual[key], value, key);
    }
  }
}
