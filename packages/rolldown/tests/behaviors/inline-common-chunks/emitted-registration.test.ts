import { describe, expect, test } from 'vitest';
import {
  buildBoth,
  buildCase,
  chunkContaining,
  expectInlined,
  expectKeptAsFile,
  runRoot,
  runRoots,
  type CaseOptions,
} from '../../src/inline-common-chunks/harness';

const options: CaseOptions = {
  input: { main: './main.js' },
  modules: {
    './shared.js': 'export let n=0; export const bump=()=>++n;',
    './entry.js': "import { bump } from './shared.js'; globalThis.__log('entry', bump());",
    './req.cjs': "require('./entry.js');",
    './main.js': `
      import { bump } from './shared.js';
      globalThis.__log('main', bump());
      globalThis.load = () => import('./entry.js').then(() => import('./req.cjs'));
    `,
  },
  output: {
    codeSplitting: {
      groups: [{ name: 'manual', test: /entry\.js$/, entriesAware: true, minSize: 48 }],
    },
  },
  files: {
    'load.js': "await import('./main.js'); await globalThis.load();",
  },
};

describe('inlineChunks registration for a merged emitted entry', () => {
  test.each([
    ['exports-only', 'exports-only', undefined],
    ['false with an emitted allow-extension signature', false, undefined],
    ['a duplication budget of one byte', 'exports-only', 1],
  ] as const)('%s', async (name, preserveEntrySignatures, maxDuplicatedSize) => {
    let referenceId: string;
    const emittedFiles: string[] = [];
    const pair = await buildBoth(name, {
      ...options,
      inputOptions: { preserveEntrySignatures },
      inline: { maxSize: 1024, maxDuplicatedSize },
      plugins: [
        {
          name: 'emit-entry',
          buildStart() {
            referenceId = this.emitFile({
              type: 'chunk',
              id: './entry.js',
              ...(preserveEntrySignatures === false && { preserveSignature: 'allow-extension' }),
            });
          },
          generateBundle() {
            emittedFiles.push(this.getFileName(referenceId));
          },
        },
      ],
    });
    expect(emittedFiles).toHaveLength(2);
    const [offFile, onFile] = emittedFiles;

    const emitted = runRoot(pair.on, onFile);
    expect(emitted.error).toBeNull();
    expect(emitted.logs).toEqual(['entry:string 1:number']);
    expect(emitted.exports).toEqual({});

    const mainFirst = runRoot(pair.off, 'load.js');
    expect(mainFirst.error).toBeNull();
    expect(mainFirst.logs).toEqual(['main:string 1:number', 'entry:string 2:number']);
    expect(runRoot(pair.on, 'load.js')).toEqual(mainFirst);

    const emittedFirst = runRoots(pair.off, [offFile, 'load.js']);
    expect(emittedFirst.error).toBeNull();
    expect(emittedFirst.logs).toEqual(['entry:string 1:number', 'main:string 2:number']);
    expect(runRoots(pair.on, [onFile, 'load.js'])).toMatchObject({
      error: null,
      logs: emittedFirst.logs,
    });

    if (maxDuplicatedSize === undefined) {
      expectInlined(pair, './shared.js');
    } else {
      expectKeptAsFile(pair, './shared.js');
      expect(chunkContaining(pair.on, './shared.js')?.fileName).toBe('shared.js');
    }
  });

  test('a dynamic-only chunk inherits the registration from its importer', async () => {
    const on = await buildCase('dynamic-only-registration', 'on', options);
    const lazy = chunkContaining(on, './entry.js');
    expect(lazy?.code).toContain('__share_require(');
    expect(lazy?.code).not.toContain('__share(');
  });
});
