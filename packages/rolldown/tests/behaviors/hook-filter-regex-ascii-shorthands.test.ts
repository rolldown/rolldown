import type { Plugin } from 'rolldown';
import { rolldown, RolldownMagicString } from 'rolldown';
import { viteAliasPlugin } from 'rolldown/experimental';
import { describe, expect, test } from 'vitest';

const supportsRegExpModifiers = (() => {
  try {
    return new RegExp('(?-i:a)', 'i').test('a');
  } catch {
    return false;
  }
})();

async function transformFilterCalled(re: RegExp, code: string): Promise<boolean> {
  let called = false;
  const virtual: Plugin = {
    name: 'virtual',
    resolveId(id) {
      if (id === 'entry') return id;
    },
    load(id) {
      if (id === 'entry') return code;
    },
  };
  const filtered: Plugin = {
    name: 'filtered',
    transform: {
      filter: { code: re },
      handler(_code, id) {
        if (id === 'entry') {
          called = true;
        }
        return null;
      },
    },
  };
  const bundle = await rolldown({ input: 'entry', plugins: [virtual, filtered] });
  try {
    await bundle.generate({});
  } finally {
    await bundle.close();
  }
  return called;
}

describe('hook filter regex matches JS semantics for ASCII shorthands (#12240)', () => {
  const cases: Array<[string, RegExp, string, boolean]> = [
    ['\\d skips Arabic-Indic digits', /\d{3}/, 'const x = "١٢٣";', false],
    ['\\d matches ASCII digits', /\d{3}/, 'const x = "123";', true],
    ['\\w skips accented letters', /\wa/, 'const x = "éa";', false],
    ['\\w matches ASCII word chars', /\wa/, 'const x = "aa";', true],
    ['\\b treats accented letters as non-word', /\bé/, 'const x = "éa";', false],
    ['\\b sees boundary between ASCII word and accented letter', /\bé/, 'const x = "aé";', true],
    [
      '\\b sees boundary before ASCII word after accented letter',
      /\bnew\s+URL\b/,
      '/* énew URL */',
      true,
    ],
    ['\\D matches Arabic-Indic digits', /"\D+"/, 'const x = "١٢٣";', true],
    ['\\W matches accented letters', /"\W"/, 'const x = "é";', true],
    ['\\B matches before accented letter', /"\Bé/, 'const x = "éa";', true],
    ['[\\d] skips Arabic-Indic digits', /[\d]{3}/, 'const x = "١٢٣";', false],
    ['[^\\w] matches accented letters', /"[^\w]"/, 'const x = "é";', true],
    ['escaped \\\\b matches literal backslash-b', /\\b/, 'const x = "\\\\b";', true],
    ['[\\b] matches backspace', /[\b]/, 'const x = "\x08";', true],
    ['[\\b] does not match b', /[\b]/, 'const x = "b";', false],
    ['\\w/i without u skips long s', /"\w"/i, 'const x = "\u017f";', false],
    ['[\\w]/i without u skips long s', /"[\w]"/i, 'const x = "\u017f";', false],
    ['[\\w-]+/i without u skips long s', /"[\w-]+"/i, 'const x = "\u017f";', false],
    ['[\\W]/i without u matches long s', /"[\W]"/i, 'const x = "\u017f";', true],
    ['[\\W]/i without u skips ASCII s', /"[\W]"/i, 'const x = "s";', false],
    ['[^\\w]/i without u matches long s', /"[^\w]"/i, 'const x = "\u017f";', true],
    ['\\w/iu includes long s', /"\w"/iu, 'const x = "\u017f";', true],
    ['\\b/iu treats long s as word char', /\b\u017f/iu, 'const x = "\u017fa";', true],
    ['\\b/i without u treats long s as non-word char', /\b\u017f/i, 'const x = "\u017fa";', false],
    ['\\s stays Unicode-aware', /\s/, 'const\u00a0x=1;', true],
  ];

  test.each(cases)('%s', async (_label, re, code, expected) => {
    expect(re.test(code)).toBe(expected);
    expect(await transformFilterCalled(re, code)).toBe(expected);
  });

  const modifierCases: Array<[string, string, string, string, boolean]> = [
    ['(?-i:\\w+)/iu skips long s', String.raw`"(?-i:\w+)"`, 'iu', 'const x = "\u017f";', false],
    ['(?i:\\w)/u includes long s', String.raw`"(?i:\w)"`, 'u', 'const x = "\u017f";', true],
  ];

  test.runIf(supportsRegExpModifiers).each(modifierCases)(
    '%s',
    async (_label, source, flags, code, expected) => {
      const re = new RegExp(source, flags);
      expect(re.test(code)).toBe(expected);
      expect(await transformFilterCalled(re, code)).toBe(expected);
    },
  );

  test('inline modifiers and non-u [\\u{...}] stay linear-time on regex crate', async () => {
    const longA = 'a'.repeat(24);
    if (supportsRegExpModifiers) {
      expect(
        await transformFilterCalled(new RegExp(String.raw`\b(?:(?:a*){2})+(?-i:x)`, 'i'), longA),
      ).toBe(false);
    }
    expect(
      await transformFilterCalled(new RegExp(String.raw`\b(?:(?:a*){2})+[\u{41}]`), longA),
    ).toBe(false);
  });

  test('string-valued codeSplitting group test preserves raw regex syntax', async () => {
    const virtual: Plugin = {
      name: 'virtual',
      resolveId(id) {
        if (id === 'entry' || id === './Dep.mjs') return id;
      },
      load(id) {
        if (id === 'entry') return 'import { v } from "./Dep.mjs"; console.log(v);';
        if (id === './Dep.mjs') return 'console.log("dep"); export const v = Math.random();';
      },
    };
    const bundle = await rolldown({ input: 'entry', plugins: [virtual] });
    try {
      const { output } = await bundle.generate({
        chunkFileNames: '[name].js',
        codeSplitting: {
          groups: [{ name: 'dep-chunk', test: String.raw`(?i)dep\.mjs$`, minSize: 0 }],
        },
      });
      expect(output.map((chunk) => chunk.fileName)).toContain('dep-chunk.js');
    } finally {
      await bundle.close();
    }
  });

  test('iu \\b/\\B hook filters and RolldownMagicString.replace stay linear-time and preserve ſ/K', async () => {
    const pathological = /\b(?:(?:a*){2})+x/iu;
    const longS = `${'a'.repeat(24)}\u017f`;
    const kelvin = `${'a'.repeat(24)}\u212a`;
    expect(await transformFilterCalled(pathological, longS)).toBe(false);
    expect(await transformFilterCalled(pathological, kelvin)).toBe(false);

    expect(new RolldownMagicString(longS).replace(pathological, '!').toString()).toBe(longS);
    expect(new RolldownMagicString(kelvin).replace(pathological, '!').toString()).toBe(kelvin);
    expect(new RolldownMagicString('\u017fa').replace(/\b\u017f/iu, '[$&]').toString()).toBe(
      '[\u017f]a',
    );
    expect(new RolldownMagicString('a\u017f').replace(/\b\u017f/iu, '[$&]').toString()).toBe(
      'a\u017f',
    );
    expect(
      new RolldownMagicString(' \u017ftyle \u212aelvin ')
        .replace(/\b(\w+)\b/giu, '<$1>')
        .toString(),
    ).toBe(' <\u017ftyle> <\u212aelvin> ');
    expect(
      new RolldownMagicString(' \u017ftyle \u212aelvin ').replace(/\b(\w+)\b/iu, '<$1>').toString(),
    ).toBe(' <\u017ftyle> \u212aelvin ');
    expect(new RolldownMagicString('a\u212a').replace(/\B\u212a/iu, '[$&]').toString()).toBe(
      'a[\u212a]',
    );
    expect(new RolldownMagicString(' \u212a').replace(/\B\u212a/iu, '[$&]').toString()).toBe(
      ' \u212a',
    );

    const pad = ' '.repeat(5000);
    expect(
      new RolldownMagicString(`const a = 1;${pad}// \u017ftyle`)
        .replace(/\bconst\b/iu, 'let')
        .toString(),
    ).toBe(`let a = 1;${pad}// \u017ftyle`);
    expect(
      new RolldownMagicString(`\u017ftyle style ${pad}`).replace(/\bstyle\b/iu, '[$&]').toString(),
    ).toBe(`[\u017ftyle] style ${pad}`);
    expect(
      new RolldownMagicString(`const ${pad}x`)
        .replace(/\b(?:const.*x|const)\b/iu, 'HIT')
        .toString(),
    ).toBe('HIT');
    if (supportsRegExpModifiers) {
      const mixedConst = new RegExp(String.raw`\b(?-i:const)\b`, 'iu');
      expect(
        new RolldownMagicString(`const a = 1;${pad}// \u017ftyle`)
          .replace(mixedConst, 'let')
          .toString(),
      ).toBe(`let a = 1;${pad}// \u017ftyle`);
      expect(
        new RolldownMagicString(`const\u017f ${pad}`).replace(mixedConst, 'let').toString(),
      ).toBe(`const\u017f ${pad}`);
      expect(
        await transformFilterCalled(new RegExp(String.raw`\b[^\W_]+(?-i:x)?\b`, 'iu'), 'desk'),
      ).toBe(true);
      expect(
        await transformFilterCalled(
          new RegExp(String.raw`\b[^\W_]+(?-i:x)?\b`, 'iu'),
          'de\u017f\u212ax',
        ),
      ).toBe(true);
      expect(
        await transformFilterCalled(new RegExp(String.raw`\b(?:(?:a*){2})+(?-i:x)\b`, 'iu'), longS),
      ).toBe(false);
      expect(
        await transformFilterCalled(new RegExp(String.raw`\b[^\W_]+(?-i:s)?\b`, 'iu'), 'desk'),
      ).toBe(true);
      expect(await transformFilterCalled(new RegExp(String.raw`(?-i:s)\b`, 'iu'), 's\u017f')).toBe(
        false,
      );
      expect(
        await transformFilterCalled(
          new RegExp(String.raw`\b(?-i:const)\s+answer\b`, 'iu'),
          `const answer = 42;\n${pad}// \u017f`,
        ),
      ).toBe(true);
    }
  });

  test('viteAliasPlugin selects and rewrites from one match result', async () => {
    const virtual: Plugin = {
      name: 'virtual',
      resolveId(id) {
        if (
          id === 'entry' ||
          id === 'replacement-\u017f.mjs' ||
          id === 'keep.mjs' ||
          id === 'fallback-keep.mjs'
        ) {
          return id;
        }
      },
      load(id) {
        if (id === 'entry') return 'import "desk-\u017f.mjs"; import "keep.mjs";';
        if (id === 'replacement-\u017f.mjs') return 'console.log("replacement module ran");';
        if (id === 'keep.mjs') return 'console.log("no-op alias preserved precedence");';
        if (id === 'fallback-keep.mjs') return 'console.log("wrong fallback ran");';
      },
    };
    const entries = [
      ...(supportsRegExpModifiers
        ? [
            {
              find: new RegExp(String.raw`^\bde[^\W_]{2}(?-i:s)?\b`, 'iu'),
              replacement: 'replacement',
            },
          ]
        : []),
      { find: 'desk-\u017f.mjs', replacement: 'replacement-\u017f.mjs' },
      { find: /^keep\.mjs$/, replacement: 'keep.mjs' },
      { find: 'keep.mjs', replacement: 'fallback-keep.mjs' },
    ];
    const bundle = await rolldown({
      input: 'entry',
      plugins: [viteAliasPlugin({ entries }), virtual],
    });
    try {
      const { output } = await bundle.generate({});
      expect(output[0].code).toContain('replacement module ran');
      expect(output[0].code).toContain('no-op alias preserved precedence');
      expect(output[0].code).not.toContain('wrong fallback ran');
    } finally {
      await bundle.close();
    }
  });
});
