import assert from 'node:assert/strict';
import fs from 'node:fs';

const dist = new URL('./dist/', import.meta.url);
const files = fs.readdirSync(dist).filter((file) => file.endsWith('.js'));
const code = files.map((file) => fs.readFileSync(new URL(file, dist), 'utf8')).join('\n');

assert.ok(!files.some((file) => ['writer.js', 'barrel.js', 'shared.js'].includes(file)), files);
assert.ok(code.includes('node:path'));
assert.ok(!code.includes('dropped'));
