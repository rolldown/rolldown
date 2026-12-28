import assert from 'node:assert/strict';
import fs from 'node:fs';
import path from 'node:path';
import { execFileSync } from 'node:child_process';

const distDir = path.resolve(import.meta.dirname, 'dist');

execFileSync(process.execPath, [path.join(distDir, 'main.js')], { stdio: 'inherit' });
execFileSync(process.execPath, [path.join(distDir, 'unused.js')], { stdio: 'inherit' });

const unusedCode = fs.readFileSync(path.join(distDir, 'unused.js'), 'utf8');
assert.ok(!unusedCode.includes('db'));
