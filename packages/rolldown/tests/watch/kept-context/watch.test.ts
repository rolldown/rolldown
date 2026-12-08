import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import type { PluginContext, RolldownWatcher } from 'rolldown';
import { watch } from 'rolldown';
import { expect, test } from 'vitest';

const FINISHED =
  'This plugin context or build data can no longer be used because its build has finished';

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
  expect(errors).toEqual([FINISHED]);
});

// A watch bundler keeps the module infos across builds, so a chunking context of an earlier build
// must not read the next build's.
test('a chunking context kept from a watch build throws in the next build', async ({
  onTestFinished,
}) => {
  const cwd = fs.mkdtempSync(path.join(os.tmpdir(), 'rolldown-watch-kept-chunking-context-'));
  const input = path.join(cwd, 'main.js');
  fs.writeFileSync(input, 'console.log(1)');
  type Ctx = { getModuleInfo(id: string): { code: string | null } | null };
  let kept: Ctx | undefined;
  const seen: string[] = [];
  const watcher = watch({
    input,
    output: {
      dir: path.join(cwd, 'dist'),
      codeSplitting: {
        groups: [
          {
            name(_id, ctx) {
              kept ??= ctx;
              return null;
            },
          },
        ],
      },
    },
    watch: { watcher: { usePolling: true, pollInterval: 50, compareContentsForPolling: true } },
    plugins: [
      {
        name: 'use-kept-chunking-context',
        buildStart() {
          if (!kept) return;
          try {
            seen.push(String(kept.getModuleInfo(input)?.code));
          } catch (error) {
            seen.push((error as Error).message);
          }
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
  expect(seen).toEqual([FINISHED]);
  expect(() => kept!.getModuleInfo(input)).toThrow(FINISHED);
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
