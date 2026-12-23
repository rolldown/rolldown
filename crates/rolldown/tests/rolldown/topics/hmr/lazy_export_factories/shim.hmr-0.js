import assert from 'node:assert';
import data, { locale } from './data.json';
import note from './note.txt';

assert.deepStrictEqual(data, { locale: 'de' });
assert.strictEqual(locale, 'de');
assert.strictEqual(note, 'hallo');

globalThis.__lazy_export_factories_patch_ran = true;
