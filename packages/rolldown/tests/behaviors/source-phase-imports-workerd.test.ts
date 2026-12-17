import { execFile } from 'node:child_process';
import { mkdtempSync, rmSync, writeFileSync } from 'node:fs';
import { createRequire } from 'node:module';
import { tmpdir } from 'node:os';
import path from 'node:path';
import { promisify } from 'node:util';
import { rolldown } from 'rolldown';
import { afterAll, expect, test } from 'vitest';

const execFileAsync = promisify(execFile);
const require = createRequire(import.meta.url);
const workerd = require('workerd') as {
  default: string;
  compatibilityDate: string;
  version: string;
};

// (module (func (export "add") (param i32 i32) (result i32) (i32.add (local.get 0) (local.get 1))))
const ADD_WASM = new Uint8Array([
  0x00, 0x61, 0x73, 0x6d, 0x01, 0x00, 0x00, 0x00, 0x01, 0x07, 0x01, 0x60, 0x02, 0x7f, 0x7f, 0x01,
  0x7f, 0x03, 0x02, 0x01, 0x00, 0x07, 0x07, 0x01, 0x03, 0x61, 0x64, 0x64, 0x00, 0x00, 0x0a, 0x09,
  0x01, 0x07, 0x00, 0x20, 0x00, 0x20, 0x01, 0x6a, 0x0b,
]);

// (module (func (export "mul") (param i32 i32) (result i32) (i32.mul (local.get 0) (local.get 1))))
const MUL_WASM = new Uint8Array([
  0x00, 0x61, 0x73, 0x6d, 0x01, 0x00, 0x00, 0x00, 0x01, 0x07, 0x01, 0x60, 0x02, 0x7f, 0x7f, 0x01,
  0x7f, 0x03, 0x02, 0x01, 0x00, 0x07, 0x07, 0x01, 0x03, 0x6d, 0x75, 0x6c, 0x00, 0x00, 0x0a, 0x09,
  0x01, 0x07, 0x00, 0x20, 0x00, 0x20, 0x01, 0x6c, 0x0b,
]);

const WORKER_TEST_HARNESS = `
import { addMod, loadAdd, loadMul } from './main.js';

export default {
  async test(_ctrl, env) {
    const syncAdd = new WebAssembly.Instance(addMod);
    const asyncAdd = await WebAssembly.instantiate(addMod);
    const sameAdd = (await loadAdd()) === addMod;
    let mulOutcome;
    try {
      const mulMod = await loadMul();
      const mulInstance = await WebAssembly.instantiate(mulMod);
      mulOutcome = {
        isMulModule: mulMod instanceof WebAssembly.Module,
        mulResult: mulInstance.exports.mul(3, 4),
      };
    } catch (error) {
      mulOutcome = {
        error: String(error),
      };
    }

    console.log(
      JSON.stringify({
        registry: env.REGISTRY,
        isAddModule: addMod instanceof WebAssembly.Module,
        syncAdd: syncAdd.exports.add(1, 2),
        asyncAdd: asyncAdd.exports.add(4, 5),
        sameAdd,
        ...mulOutcome,
      }),
    );
  },
};
`;

const tempDirs: string[] = [];

afterAll(() => {
  for (const dir of tempDirs) {
    rmSync(dir, { recursive: true, force: true });
  }
});

async function runWorkerdAcrossRegistries(
  distDir: string,
  outputs: Array<{ type: 'chunk' | 'asset'; fileName: string }>,
  harness: string,
) {
  writeFileSync(path.join(distDir, 'worker.js'), harness);

  const moduleEntries = [
    `(name = "worker.js", esModule = embed "worker.js")`,
    ...outputs.map((item) => {
      const escaped = JSON.stringify(item.fileName);
      if (item.type === 'chunk') {
        return `(name = ${escaped}, esModule = embed ${escaped})`;
      }
      expect(item.fileName).toMatch(/\.wasm$/);
      return `(name = ${escaped}, wasm = embed ${escaped})`;
    }),
  ];

  // Cloudflare Workers runs static `import source` natively in both module registries. Dynamic
  // `import.source()` (emitted directly for `loadMul`) requires the new module registry (default
  // from 2026-11-17 onward), while same-chunk `loadAdd` reuses the static binding on both.
  // See internal-docs/source-phase-imports/design.md, principle 3.
  const capnp = `using Workerd = import "/workerd/workerd.capnp";

const config :Workerd.Config = (
  services = [
    (name = "legacy-registry", worker = .legacyWorker),
    (name = "new-registry", worker = .newWorker),
  ],
);

const modules :List(Workerd.Worker.Module) = [
  ${moduleEntries.join(',\n  ')},
];

const legacyWorker :Workerd.Worker = (
  modules = .modules,
  bindings = [(name = "REGISTRY", text = "legacy")],
  compatibilityDate = "2026-01-01",
);

const newWorker :Workerd.Worker = (
  modules = .modules,
  bindings = [(name = "REGISTRY", text = "current")],
  compatibilityDate = ${JSON.stringify(workerd.compatibilityDate)},
);
`;
  writeFileSync(path.join(distDir, 'config.capnp'), capnp);

  const { stdout } = await execFileAsync(workerd.default, ['test', 'config.capnp'], {
    cwd: distDir,
    encoding: 'utf8',
    timeout: 15_000,
  });

  return stdout
    .trim()
    .split(/\r?\n/)
    .map((line) => JSON.parse(line));
}

test('preserve wasm source phase output runs in workerd across both module registries', async () => {
  const root = mkdtempSync(path.join(tmpdir(), 'rolldown-wasm-source-phase-workerd-'));
  tempDirs.push(root);

  writeFileSync(path.join(root, 'add.wasm'), ADD_WASM);
  writeFileSync(path.join(root, 'mul.wasm'), MUL_WASM);
  writeFileSync(
    path.join(root, 'main.js'),
    [
      "import source addMod from './add.wasm';",
      'export { addMod };',
      "export const loadAdd = () => import.source('./add.wasm');",
      "export const loadMul = () => import.source('./mul.wasm');",
      '',
    ].join('\n'),
  );

  const distDir = path.join(root, 'dist');
  const bundle = await rolldown({
    cwd: root,
    input: path.join(root, 'main.js'),
    platform: 'neutral',
    experimental: {
      wasmSourcePhase: 'preserve',
    },
    onwarn(warning, defaultHandler) {
      if (warning.code === 'INEFFECTIVE_DYNAMIC_IMPORT') return;
      defaultHandler(warning);
    },
  });

  let outputs;
  try {
    ({ output: outputs } = await bundle.write({
      dir: distDir,
      format: 'esm',
    }));
  } finally {
    await bundle.close();
  }

  const chunks = outputs.filter((item) => item.type === 'chunk');
  expect(chunks.map((chunk) => chunk.fileName)).toEqual(['main.js']);
  const mainChunk = chunks[0];
  expect(mainChunk.code).toMatch(/import source \w+ from "\.\/assets\/add-[\w-]+\.wasm";/);
  expect(mainChunk.code).toMatch(/import\.source\("\.\/assets\/mul-[\w-]+\.wasm"\)/);
  expect(mainChunk.code).not.toContain('fetch(');
  expect(mainChunk.code).not.toContain('readFileSync');

  const results = await runWorkerdAcrossRegistries(distDir, outputs, WORKER_TEST_HARNESS);

  expect(results).toEqual([
    {
      registry: 'legacy',
      isAddModule: true,
      syncAdd: 3,
      asyncAdd: 9,
      sameAdd: true,
      error: 'Error: Not supported',
    },
    {
      registry: 'current',
      isAddModule: true,
      syncAdd: 3,
      asyncAdd: 9,
      sameAdd: true,
      isMulModule: true,
      mulResult: 12,
    },
  ]);
});

test('same-chunk default-import TLA and preserve strictExecutionOrder work in both workerd registries', async () => {
  const root = mkdtempSync(path.join(tmpdir(), 'rolldown-wasm-source-phase-workerd-same-chunk-'));
  tempDirs.push(root);

  writeFileSync(path.join(root, 'add.wasm'), ADD_WASM);
  writeFileSync(
    path.join(root, 'early.js'),
    "export const earlyAdd = import.source('./add.wasm');\nawait Promise.resolve();\n",
  );
  writeFileSync(
    path.join(root, 'main.js'),
    [
      "import { earlyAdd } from './early.js';",
      "import source addMod from './add.wasm';",
      'export { earlyAdd, addMod };',
      "export const loadAdd = () => import.source('./add.wasm');",
      '',
    ].join('\n'),
  );

  const harness = `
import { earlyAdd, addMod, loadAdd } from './main.js';
export default {
  async test(_ctrl, env) {
    const earlyMod = await earlyAdd;
    const lazyMod = await loadAdd();
    console.log(JSON.stringify({
      registry: env.REGISTRY,
      earlyType: typeof earlyMod,
      earlySame: earlyMod === addMod,
      lazySame: lazyMod === addMod,
      sum: new WebAssembly.Instance(earlyMod).exports.add(1, 2),
    }));
  },
};
`;

  for (const [name, wasmSourcePhase, strictExecutionOrder] of [
    ['default-import-tla', 'default-import', false],
    ['preserve-strict', 'preserve', true],
  ] as const) {
    for (const codeSplitting of [true, false]) {
      const distDir = path.join(root, `dist-${name}-${codeSplitting}`);
      const bundle = await rolldown({
        cwd: root,
        input: path.join(root, 'main.js'),
        platform: 'neutral',
        experimental: { wasmSourcePhase },
        onwarn(warning, defaultHandler) {
          if (warning.code === 'INEFFECTIVE_DYNAMIC_IMPORT') return;
          defaultHandler(warning);
        },
      });
      let outputs;
      try {
        ({ output: outputs } = await bundle.write({
          dir: distDir,
          format: 'esm',
          codeSplitting,
          strictExecutionOrder,
        }));
      } finally {
        await bundle.close();
      }
      const results = await runWorkerdAcrossRegistries(distDir, outputs, harness);
      expect(results, `${name} split=${codeSplitting}`).toEqual([
        { registry: 'legacy', earlyType: 'object', earlySame: true, lazySame: true, sum: 3 },
        { registry: 'current', earlyType: 'object', earlySame: true, lazySame: true, sum: 3 },
      ]);
    }
  }
});
