import { rolldown, type RolldownLog, type RolldownOutput } from 'rolldown';
import { expect, test } from 'vitest';

const warning = expect.objectContaining({
  code: 'INVALID_OPTION',
  message: expect.stringContaining('`experimental.onDemandWrapping` has no effect'),
});

async function createBundle(onDemandWrapping?: boolean) {
  const warnings: RolldownLog[] = [];
  const bundle = await rolldown({
    input: 'entry.js',
    preserveEntrySignatures: false,
    experimental: onDemandWrapping === undefined ? undefined : { onDemandWrapping },
    plugins: [
      {
        name: 'virtual-modules',
        resolveId(id) {
          if (id === 'entry.js' || id === './lazy.js') return `\0${id}`;
        },
        load(id) {
          if (id === '\0entry.js') return "import('./lazy.js').then(console.log);";
          if (id === '\0./lazy.js') return 'export const value = 42;';
        },
      },
    ],
    onwarn(log) {
      warnings.push(log);
    },
  });
  return { bundle, warnings };
}

function files({ output }: RolldownOutput) {
  return Object.fromEntries(
    output.map((file) => [file.fileName, file.type === 'chunk' ? file.code : file.source]),
  );
}

test.each([
  { label: 'omitted', output: {} },
  { label: 'false', output: { strictExecutionOrder: false } },
  {
    label: 'omitted and an inline common chunks size of 0',
    output: { codeSplitting: { experimentalInlineCommonChunks: { maxSize: 0 } } },
  },
  {
    label: 'omitted and inline common chunks without a size',
    output: { codeSplitting: { experimentalInlineCommonChunks: {} } },
  },
])(
  'warns with strict execution order $label and leaves the output unchanged',
  async ({ output }) => {
    const enabled = await createBundle(true);
    await using bundle = enabled.bundle;
    const control = await createBundle();
    await using controlBundle = control.bundle;

    expect(files(await bundle.generate(output))).toEqual(
      files(await controlBundle.generate(output)),
    );
    expect(enabled.warnings).toEqual([warning]);
    expect(control.warnings).toEqual([]);
  },
);

test.each([undefined, false])('does not warn when on-demand wrapping is %s', async (option) => {
  const { bundle, warnings } = await createBundle(option);
  await using current = bundle;
  await current.generate({ strictExecutionOrder: false });
  expect(warnings).toEqual([]);
});

test('warns only for the output with strict execution order disabled', async () => {
  const { bundle, warnings } = await createBundle(true);
  await using current = bundle;
  await current.generate({ strictExecutionOrder: true });
  expect(warnings).toEqual([]);
  await current.generate({ strictExecutionOrder: false });
  expect(warnings).toEqual([warning]);
});

test('retains the inline common chunks error when the size limit enables strict execution order', async () => {
  const output = { codeSplitting: { experimentalInlineCommonChunks: { maxSize: 100 } } };
  const { bundle, warnings } = await createBundle(true);
  await using current = bundle;

  await expect(current.generate(output)).rejects.toThrow(
    '`experimental.onDemandWrapping` to be off',
  );
  expect(warnings).toEqual([]);

  const control = await createBundle(false);
  await using controlBundle = control.bundle;
  await controlBundle.generate(output);
  expect(control.warnings).toEqual([]);
});
