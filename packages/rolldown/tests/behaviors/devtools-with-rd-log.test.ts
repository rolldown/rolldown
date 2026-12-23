import { execFileSync } from 'node:child_process';
import { mkdtempSync, readFileSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';

import { expect, test } from 'vitest';

// `RD_LOG` installs the trace subscriber when rolldown is imported, before devtools turns on.
test('devtools emits data when `RD_LOG` is set', () => {
  const cwd = mkdtempSync(join(tmpdir(), 'rolldown-devtools-rd-log-'));
  writeFileSync(join(cwd, 'main.js'), 'console.log(1);\n');

  execFileSync(
    process.execPath,
    [
      '--input-type=module',
      '-e',
      `const { rolldown } = await import('rolldown');
       const bundle = await rolldown({ cwd: ${JSON.stringify(cwd)}, input: 'main.js', devtools: { sessionId: 'rd-log' } });
       await bundle.generate();
       await bundle.close();`,
    ],
    {
      cwd: import.meta.dirname,
      env: { ...process.env, RD_LOG: 'warn', RD_LOG_OUTPUT: 'readable' },
      encoding: 'utf8',
    },
  );

  const logs = readFileSync(join(cwd, 'node_modules/.rolldown/rd-log/logs.json'), 'utf8');
  expect(logs).toContain('"ModuleGraphReady"');
});
