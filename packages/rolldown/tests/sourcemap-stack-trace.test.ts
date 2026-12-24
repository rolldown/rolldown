import { spawnSync } from 'node:child_process';
import { mkdtemp, rm, writeFile } from 'node:fs/promises';
import os from 'node:os';
import path from 'node:path';

import { rolldown } from 'rolldown';
import { expect, test } from 'vitest';

const errorMessage = 'sourcemap stack trace test';

function runThrowingModule(file: string, sourceMaps: boolean) {
  const child = spawnSync(
    process.execPath,
    [sourceMaps ? '--enable-source-maps' : '--no-enable-source-maps', file],
    { encoding: 'utf8', timeout: 5_000 },
  );

  expect(child.error).toBeUndefined();
  expect(child.signal).toBeNull();
  expect(child.status, child.stderr).toBe(1);
  expect(child.stderr).toContain('Error: ' + errorMessage);
  return child.stderr;
}

test('Node stack traces map back to a CommonJS getter and its caller', async () => {
  const dir = await mkdtemp(path.join(os.tmpdir(), 'rolldown-stack-trace-'));
  try {
    const entry = path.join(dir, 'entry.mjs');
    const dependency = path.join(dir, 'dependency.cjs');
    const output = path.join(dir, 'bundle.mjs');

    await writeFile(
      entry,
      "import mod from './dependency.cjs';\n\nconst foo = mod.version.startsWith('1');\nexport { foo };\n",
    );
    await writeFile(
      dependency,
      "Object.defineProperty(exports, 'version', {\n  get() {\n    throw new Error(" +
        JSON.stringify(errorMessage) +
        ');\n  },\n});\n',
    );

    const bundle = await rolldown({ input: entry });
    try {
      await bundle.write({ file: output, format: 'esm', sourcemap: true });
    } finally {
      await bundle.close();
    }

    const getterFrame = /^\s+at [^\r\n]*[/\\]dependency\.cjs:3:11(?:\)|\r?$)/m;
    const callerFrame = /^\s+at [^\r\n]*[/\\]entry\.mjs:3:17(?:\)|\r?$)/m;

    const original = runThrowingModule(entry, false);
    expect(original).toMatch(getterFrame);
    expect(original).toMatch(callerFrame);

    const mapped = runThrowingModule(output, true);
    expect(mapped).toMatch(getterFrame);
    expect(mapped).toMatch(callerFrame);

    const unmapped = runThrowingModule(output, false);
    expect(unmapped).toMatch(/^\s+at [^\r\n]*[/\\]bundle\.mjs:\d+:\d+(?:\)|\r?$)/m);
    expect(unmapped).not.toMatch(getterFrame);
    expect(unmapped).not.toMatch(callerFrame);
  } finally {
    await rm(dir, { recursive: true, force: true });
  }
});
