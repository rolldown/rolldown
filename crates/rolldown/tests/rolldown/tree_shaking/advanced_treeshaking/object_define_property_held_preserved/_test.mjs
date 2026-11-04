import assert from 'node:assert';

import { done } from './dist/main.js';
assert.strictEqual(done, true);
assert.deepStrictEqual(globalThis.log, [
  'LIVE_same_key_twice',
  'LIVE_same_key_in_properties',
  'LIVE_repeated_map_key',
  'LIVE_after_freeze',
  'LIVE_loop',
  'LIVE_key_not_literal',
  'LIVE_invalid_descriptor',
  'LIVE_not_configurable_now',
  'LIVE_hidden_configurable',
  'LIVE_hidden_configurable_properties',
  'LIVE_negative_zero',
  'LIVE_number_and_string_key',
  'LIVE_array_length',
  'LIVE_descriptor_proto',
  'LIVE_descriptor_getter',
  'LIVE_read',
  'LIVE_setter',
  'LIVE_closure',
  'LIVE_used_result',
  'LIVE_export_declaration',
  'LIVE_export_specifier',
  'LIVE_eval',
]);
