import { execa } from 'execa';
import { fileURLToPath } from 'node:url';
import { isWasiTest } from 'rolldown-tests/utils';
import { describe, test } from 'vitest';

const workerScript = fileURLToPath(
  new URL('./magic-string-external-memory-gc.mjs', import.meta.url),
);

describe.skipIf(isWasiTest)('MagicString and source map external memory reporting', () => {
  test(
    'RolldownMagicString wrappers trigger V8 collection without --expose-gc',
    { timeout: 60_000 },
    async () => {
      await execa(process.execPath, [workerScript, 'magic-string'], { timeout: 50_000 });
    },
  );

  test(
    'BindingSourceMap and BindingDecodedMap wrappers trigger V8 collection without --expose-gc',
    { timeout: 60_000 },
    async () => {
      await execa(process.execPath, [workerScript, 'source-map'], { timeout: 50_000 });
    },
  );

  test(
    'validation errors and sendMagicString handoff finalize cleanly under explicit GC',
    { timeout: 60_000 },
    async () => {
      await execa(process.execPath, ['--expose-gc', workerScript, 'handoff'], { timeout: 50_000 });
    },
  );
});
