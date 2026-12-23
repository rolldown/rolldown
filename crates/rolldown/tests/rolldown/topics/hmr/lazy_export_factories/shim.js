import assert from 'node:assert';
import data, { locale } from './data.json';
import note from './note.txt';

assert.deepStrictEqual(data, { locale: 'en' });
assert.strictEqual(locale, 'en');
assert.strictEqual(note, 'hello');
