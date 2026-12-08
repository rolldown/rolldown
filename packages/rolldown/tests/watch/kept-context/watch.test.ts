import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import type { PluginContext, RolldownWatcher } from 'rolldown';
import { watch } from 'rolldown';
import { expect, test } from 'vitest';

// A watch build ends when the next one starts, so a kept context of the previous build throws
// instead of reading the data that the rebuild cleared.
test('a plugin context kept from a watch build throws in the next build', async ({
  onTestFinished,
}) => {
  const cwd = fs.mkdtempSync(path.join(os.tmpdir(), 'rolldown-watch-kept-context-'));
  const input = path.join(cwd, 'main.js');
  fs.writeFileSync(input, 'console.log(1)');
  let kept: PluginContext | undefined;
  const keep = (context: PluginContext) => {
    kept = context;
  };
  const errors: string[] = [];
  const watcher = watch({
    input,
    output: { dir: path.join(cwd, 'dist') },
    watch: { watcher: { usePolling: true, pollInterval: 50, compareContentsForPolling: true } },
    plugins: [
      {
        name: 'keep-context',
        buildStart() {
          if (kept) {
            try {
              kept.getModuleIds();
            } catch (error) {
              errors.push((error as Error).message);
            }
          }
          keep(this);
        },
      },
    ],
  });
  onTestFinished(async () => {
    await watcher.close();
    fs.rmSync(cwd, { recursive: true, force: true });
  });
  await waitForBuild(watcher);
  expect(kept).toBeDefined();

  const rebuilt = waitForBuild(watcher);
  fs.writeFileSync(input, 'console.log(2)');
  await rebuilt;
  expect(errors).toEqual([
    'This plugin context can no longer be used because its build has finished',
  ]);
});

function waitForBuild(watcher: RolldownWatcher): Promise<void> {
  return new Promise((resolve, reject) => {
    watcher.on('event', async function listener(event) {
      if (event.code === 'BUNDLE_END' || event.code === 'ERROR') {
        watcher.off('event', listener);
        await event.result.close();
        if (event.code === 'ERROR') reject(event.error);
        else resolve();
      }
    });
  });
}
