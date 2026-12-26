import fs from 'node:fs';
import assert from 'node:assert';
import path from 'path';
import './dist/main.js';

const file = fs.readFileSync(path.resolve(import.meta.dirname, './dist/main.js'), 'utf-8');

assert.ok(!file.includes('unused'));
