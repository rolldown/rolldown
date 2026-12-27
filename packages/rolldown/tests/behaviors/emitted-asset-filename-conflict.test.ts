import type { InputOptions, Plugin, RolldownLog, RolldownOutput } from 'rolldown';
import { rolldown } from 'rolldown';
import { expect, test } from 'vitest';

async function createBundle(plugins: Plugin[], checks?: InputOptions['checks']) {
  const warnings: RolldownLog[] = [];
  const bundle = await rolldown({
    input: 'entry',
    checks,
    plugins: [
      {
        name: 'virtual',
        resolveId(id) {
          if (id === 'entry') return id;
        },
        load(id) {
          if (id === 'entry') return 'console.log("entry");';
        },
      },
      ...plugins,
    ],
    onwarn(warning) {
      warnings.push(warning);
    },
  });
  return { bundle, warnings };
}

function conflicts(warnings: RolldownLog[]) {
  return warnings.filter((warning) => warning.code === 'FILE_NAME_CONFLICT');
}

function assetSource(output: RolldownOutput, fileName: string) {
  const asset = output.output.find((file) => file.type === 'asset' && file.fileName === fileName);
  expect(asset?.type).toBe('asset');
  return asset?.type === 'asset' ? asset.source : undefined;
}

test('warns once for an exact fileName emitted twice with different sources and keeps the last', async () => {
  const { bundle, warnings } = await createBundle([
    {
      name: 'emit-assets',
      generateBundle() {
        this.emitFile({ type: 'asset', fileName: 'a.txt', source: 'first' });
        this.emitFile({ type: 'asset', fileName: 'a.txt', source: 'second' });
      },
    },
  ]);
  await using current = bundle;

  const output = await current.generate({ format: 'esm' });

  expect(conflicts(warnings)).toHaveLength(1);
  expect(assetSource(output, 'a.txt')).toBe('second');
});

test('warns once when separate plugins emit an exact fileName with different sources', async () => {
  const { bundle, warnings } = await createBundle([
    {
      name: 'first-asset',
      generateBundle() {
        this.emitFile({ type: 'asset', fileName: 'a.txt', source: 'first' });
      },
    },
    {
      name: 'second-asset',
      generateBundle() {
        this.emitFile({ type: 'asset', fileName: 'a.txt', source: 'second' });
      },
    },
  ]);
  await using current = bundle;

  await current.generate({ format: 'esm' });

  expect(conflicts(warnings)).toHaveLength(1);
});

test('does not warn for an exact fileName emitted twice with the same source', async () => {
  const { bundle, warnings } = await createBundle([
    {
      name: 'emit-assets',
      generateBundle() {
        this.emitFile({ type: 'asset', fileName: 'a.txt', source: 'same' });
        this.emitFile({ type: 'asset', fileName: 'a.txt', source: 'same' });
      },
    },
  ]);
  await using current = bundle;

  const output = await current.generate({ format: 'esm' });

  expect(conflicts(warnings)).toEqual([]);
  expect(assetSource(output, 'a.txt')).toBe('same');
});

test('does not warn for an exact fileName conflict when the check is disabled', async () => {
  const { bundle, warnings } = await createBundle(
    [
      {
        name: 'emit-assets',
        generateBundle() {
          this.emitFile({ type: 'asset', fileName: 'a.txt', source: 'first' });
          this.emitFile({ type: 'asset', fileName: 'a.txt', source: 'second' });
        },
      },
    ],
    { filenameConflict: false },
  );
  await using current = bundle;

  const output = await current.generate({ format: 'esm' });

  expect(conflicts(warnings)).toEqual([]);
  expect(assetSource(output, 'a.txt')).toBe('second');
});

test('does not warn when separate outputs emit an exact fileName with different sources', async () => {
  const { bundle, warnings } = await createBundle([
    {
      name: 'emit-assets',
      generateBundle(options) {
        this.emitFile({ type: 'asset', fileName: 'a.txt', source: options.format });
      },
    },
  ]);
  await using current = bundle;

  const esm = await current.generate({ format: 'esm' });
  const cjs = await current.generate({ format: 'cjs' });

  expect(conflicts(warnings)).toEqual([]);
  expect(assetSource(esm, 'a.txt')).toBe('es');
  expect(assetSource(cjs, 'a.txt')).toBe('cjs');
});

test('does not warn when a plugin deletes an emitted file before replacing it', async () => {
  const { bundle, warnings } = await createBundle([
    {
      name: 'replace-deleted-asset',
      buildStart() {
        this.emitFile({ type: 'asset', fileName: 'a.txt', source: 'first' });
      },
      generateBundle(_, output) {
        delete output['a.txt'];
        this.emitFile({ type: 'asset', fileName: 'a.txt', source: 'second' });
      },
    },
  ]);
  await using current = bundle;

  const output = await current.generate({ format: 'esm' });

  expect(conflicts(warnings)).toEqual([]);
  expect(assetSource(output, 'a.txt')).toBe('second');
});

test('does not warn when a later plugin emits a file deleted by an earlier plugin', async () => {
  const { bundle, warnings } = await createBundle([
    {
      name: 'emit-original-asset',
      buildStart() {
        this.emitFile({ type: 'asset', fileName: 'a.txt', source: 'first' });
      },
    },
    {
      name: 'delete-asset',
      generateBundle(_, output) {
        delete output['a.txt'];
      },
    },
    {
      name: 'emit-replacement',
      generateBundle() {
        this.emitFile({ type: 'asset', fileName: 'a.txt', source: 'second' });
      },
    },
  ]);
  await using current = bundle;

  const output = await current.generate({ format: 'esm' });

  expect(conflicts(warnings)).toEqual([]);
  expect(assetSource(output, 'a.txt')).toBe('second');
});

test('does not warn when a later plugin emits a file renamed by an earlier plugin', async () => {
  const { bundle, warnings } = await createBundle([
    {
      name: 'rename-asset',
      buildStart() {
        this.emitFile({ type: 'asset', fileName: 'a.txt', source: 'first' });
      },
      generateBundle(_, output) {
        output['a.txt'].fileName = 'b.txt';
      },
    },
    {
      name: 'emit-replacement',
      generateBundle() {
        this.emitFile({ type: 'asset', fileName: 'a.txt', source: 'second' });
      },
    },
  ]);
  await using current = bundle;

  const output = await current.generate({ format: 'esm' });

  expect(conflicts(warnings)).toEqual([]);
  expect(assetSource(output, 'a.txt')).toBe('second');
  expect(assetSource(output, 'b.txt')).toBe('first');
});

test('sorts exact fileName conflict warnings by file name', async () => {
  const fileNames = ['c.txt', 'a.txt', 'b.txt', 'e.txt', 'd.txt'];
  const { bundle, warnings } = await createBundle([
    {
      name: 'emit-conflicting-assets',
      generateBundle() {
        for (const fileName of fileNames) {
          this.emitFile({ type: 'asset', fileName, source: 'first' });
          this.emitFile({ type: 'asset', fileName, source: 'second' });
        }
      },
    },
  ]);
  await using current = bundle;
  await current.generate({ format: 'esm' });

  expect(
    conflicts(warnings).map(
      (warning) => /The emitted file (.+?) overwrites/.exec(warning.message)?.[1],
    ),
  ).toEqual(['a.txt', 'b.txt', 'c.txt', 'd.txt', 'e.txt']);
});
