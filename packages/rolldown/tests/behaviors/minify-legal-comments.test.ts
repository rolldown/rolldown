import type { InputOptions, MinifyOptions, OutputOptions, RolldownLog } from 'rolldown';
import { rolldown } from 'rolldown';
import { expect, test } from 'vitest';

type LegalComments = Exclude<MinifyOptions['codegen'], boolean | undefined>['legalComments'];

const entryLicense = '/*! entry license */';
const depLicense = '/*! dep license */';
const sources: Record<string, string> = {
  entry: `${entryLicense}\nconsole.log('entry');\nimport('dep');`,
  dep: `${depLicense}\nconsole.log('dep');`,
};

async function generate(
  legalComments: LegalComments,
  onLog?: InputOptions['onLog'],
  outputOptions?: OutputOptions,
) {
  const bundle = await rolldown({
    input: 'entry',
    onLog,
    plugins: [{ name: 'virtual', resolveId: (id) => id, load: (id) => sources[id] }],
  });
  try {
    const { output } = await bundle.generate({
      ...outputOptions,
      minify: { codegen: { legalComments } },
    });
    return output;
  } finally {
    await bundle.close();
  }
}

test('minify.codegen.legalComments none strips legal comments', async () => {
  const [entry] = await generate('none');
  expect(entry.code).not.toContain(entryLicense);
});

test('minify.codegen.legalComments none preserves ordinary JSDoc when keeping whitespace', async () => {
  const legalJsdoc = '/** @license MIT */';
  const jsdoc = '/** doc */';
  const testSources: Record<string, string> = {
    entry: `${legalJsdoc}\n${jsdoc}\nexport function answer() { return 42; }`,
  };
  const bundle = await rolldown({
    input: 'entry',
    plugins: [{ name: 'virtual', resolveId: (id) => id, load: (id) => testSources[id] }],
  });
  try {
    const {
      output: [entry],
    } = await bundle.generate({
      minify: { codegen: { legalComments: 'none', removeWhitespace: false } },
    });
    expect(entry.code).not.toContain(legalJsdoc);
    expect(entry.code).toContain(jsdoc);
  } finally {
    await bundle.close();
  }
});

test('minify.codegen.legalComments inline keeps legal comments when comments.legal is false', async () => {
  const banner = '/*! banner license */';
  const [entry] = await generate('inline', undefined, { banner, comments: { legal: false } });
  expect(entry.code.split('\n', 1)[0]).toBe(banner);
});

test('minify.codegen.legalComments eof moves legal comments to the end of each chunk', async () => {
  const output = await generate('eof');
  expect(output).toHaveLength(2);
  expect(output[0].code.trimEnd().split('\n').at(-1)).toBe(entryLicense);
  expect(output[1]).toMatchObject({
    type: 'chunk',
    code: expect.stringMatching(/\/\*! dep license \*\/\s*$/),
  });
});

test('minify.codegen.legalComments external and linked warn once per build', async () => {
  const baseline = await generate(undefined);
  for (const legalComments of ['external', { linked: 'LICENSE.txt' }] as const) {
    const warnings: RolldownLog[] = [];
    const output = await generate(legalComments, (level, log) => {
      if (level === 'warn') warnings.push(log);
    });
    expect(output).toEqual(baseline);
    expect(warnings).toEqual([
      expect.objectContaining({
        code: 'INVALID_OPTION',
        message: expect.stringContaining(
          "`output.minify.codegen.legalComments` values 'external' and { linked } do not take effect when minifying yet.",
        ),
      }),
    ]);
  }
});
