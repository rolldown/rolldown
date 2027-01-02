// The Vite config shim: builds the app with the rolldown metrics report on EVERY
// environment (one directory per output dir), sourcemaps on the worker environment, and two
// variants behind environment variables - a worker-only rebuild for the loop and the
// preserveModules attribution build. It wraps the app's own config without editing it.
//
// Every environment must carry the report: the devtools tracer is process-global, and an
// environment built without it in the same process writes a full JSON-lines log under
// node_modules/.rolldown/unknown-session (hundreds of MB on a real app).

import fs from 'node:fs';
import path from 'node:path';

export const SHIM_FILE = 'perf-kit.vite.config.ts';
export const ATTRIB_DIR = 'dist-attrib';

/**
 * The attribution build's worker directory. The shim names it after the environment (`ssr`),
 * which can differ from the regular output directory (`dist/server` in TanStack Start and
 * React Router apps); then the only directory with a `wrangler.json` is the one.
 */
export function attribOutDir(attribRoot, workerName) {
  const named = path.join(attribRoot, workerName);
  if (fs.existsSync(path.join(named, 'wrangler.json')) || !fs.existsSync(attribRoot)) return named;
  const found = fs
    .readdirSync(attribRoot)
    .filter((d) => fs.existsSync(path.join(attribRoot, d, 'wrangler.json')));
  return found.length === 1 ? path.join(attribRoot, found[0]) : named;
}

export function viteConfigShim(baseConfigFile) {
  return `// Written by perf-kit (worker-config). Wraps ${baseConfigFile} without editing it.
//   npx vite build --config ${SHIM_FILE}                         full build, report per environment
//   ROLLDOWN_PERF_KIT_WORKER_ONLY=1 npx vite build --config ${SHIM_FILE}  rebuild only the worker environment
//   ROLLDOWN_PERF_KIT_ATTRIB=1 npx vite build --config ${SHIM_FILE}       attribution build into ${ATTRIB_DIR}/ (preserveModules)
import fs from 'node:fs';
import path from 'node:path';
import { createRequire } from 'node:module';
import { mergeConfig } from 'vite';
import base from './${baseConfigFile.replace(/\.[cm]?[jt]s$/, '')}';

// A rolldown without the report mode takes \`devtools\` as the plain tracer and writes the
// full event log (hundreds of MB per build) instead of the report. Refuse to build on one.
function assertReportMode() {
  const here = createRequire(import.meta.url);
  let from = here;
  try { from = createRequire(fs.realpathSync(here.resolve('vite/package.json'))); } catch {}
  const pkg = JSON.parse(fs.readFileSync(from.resolve('rolldown/package.json'), 'utf8'));
  const dist = path.join(path.dirname(fs.realpathSync(from.resolve('rolldown/package.json'))), 'dist');
  const stack = [dist];
  while (stack.length) {
    const dir = stack.pop()!;
    for (const e of fs.readdirSync(dir, { withFileTypes: true })) {
      const f = path.join(dir, e.name);
      if (e.isDirectory()) stack.push(f);
      else if (/\\.d\\.[cm]?ts$/.test(e.name) && /mode\\?:\\s*['"]full['"]\\s*\\|\\s*['"]report['"]/.test(fs.readFileSync(f, 'utf8'))) return;
    }
  }
  throw new Error(
    \`perf-kit: rolldown \${pkg.version} at \${dist} has no devtools report mode; a build with this config would write the full event log instead of the report. Run \\\`rolldown-install --app <appDir>\\\` first (\\\`--from <built packages/rolldown>\\\` when no checkout sits next to perf-kit).\`,
  );
}

export default async (env: any) => {
  assertReportMode();
  const resolved = typeof base === 'function' ? await (base as any)(env) : await base;
  const attrib = process.env.ROLLDOWN_PERF_KIT_ATTRIB === '1';
  const workerOnly = attrib || process.env.ROLLDOWN_PERF_KIT_WORKER_ONLY === '1';
  // The Cloudflare plugin drops \`assets\` from the worker's wrangler.json when the client
  // environment was not built in the same run; the worker-only rebuild puts it back.
  const savedAssets = new Map<string, unknown>();
  return mergeConfig(resolved, {
    // React Router first empties its build folder, which holds the regular server build.
    ...(attrib ? { build: { emptyOutDir: false } } : {}),
    ...(workerOnly
      ? {
          builder: {
            buildApp: async (builder: any) => {
              for (const name of Object.keys(builder.environments)) {
                if (name === 'client') continue;
                const environment = builder.environments[name];
                const file = path.resolve(builder.config.root, environment.config.build.outDir, 'wrangler.json');
                try {
                  const assets = JSON.parse(fs.readFileSync(file, 'utf8')).assets;
                  if (assets) savedAssets.set(file, assets);
                } catch {}
                await builder.build(environment);
              }
            },
          },
        }
      : {}),
    plugins: [
      {
        name: 'perf-kit:keep-assets',
        // Runs after the Cloudflare plugin's own post-order buildApp hook, which drops the field.
        buildApp: {
          order: 'post',
          handler() {
            for (const [file, assets] of savedAssets) {
              try {
                const config = JSON.parse(fs.readFileSync(file, 'utf8'));
                if (config.assets) continue;
                config.assets = assets;
                fs.writeFileSync(file, JSON.stringify(config));
              } catch {}
            }
          },
        },
      },
      {
        name: 'perf-kit',
        generateBundle(_options: any, bundle: Record<string, any>) {
          // rolldown's preserveModules output ends every CommonJS file with an eager
          // \`export default require_x();\`. In a require cycle that call reaches a wrapper whose
          // file has not run yet ("require_x is not a function"), and the attribution build
          // throws at import (rolldown#11348). Most importers use the named wrapper, so this build drops the eager
          // line where no file imports the default export; the cycle then resolves at the require site, as in node.
          // The line is the last one of the file, so the sourcemap of the lines above stays right. The entry keeps
          // its default export: that is the Worker's interface, and perf-kit imports it.
          if (!attrib) return;
          const chunks = Object.values(bundle).filter((file) => file.type === 'chunk');
          const defaultUsed = new Set<string>(chunks.flatMap((chunk) => chunk.dynamicImports));
          for (const file of chunks.flatMap((chunk) => chunk.imports)) defaultUsed.delete(file);
          // The files that startup loads. One of them keeps the line only if another one imports its default export.
          const startup = new Set(chunks.filter((chunk) => chunk.isEntry).map((chunk) => chunk.fileName));
          for (const file of startup) for (const next of bundle[file]?.imports ?? []) startup.add(next);
          for (const { fileName, code } of chunks) {
            for (const node of this.parse(code).body) {
              if (node.type !== 'ImportDeclaration' || node.specifiers[0]?.type !== 'ImportDefaultSpecifier') continue;
              const file = path.posix.join(path.posix.dirname(fileName), node.source.value);
              if (startup.has(fileName) || !startup.has(file)) defaultUsed.add(file);
            }
          }
          for (const chunk of Object.values(bundle)) {
            if (chunk.type !== 'chunk' || chunk.isEntry || defaultUsed.has(chunk.fileName)) continue;
            const code = chunk.code.replace(/^export default require_[\\w$]+\\(\\);\\n?/m, '');
            if (code !== chunk.code) chunk.code = code;
          }
        },
        // Version 2 of the Cloudflare plugin empties .cloudflare/output before a build and writes
        // the Worker's config into it after. The attribution build leaves the regular one alone.
        configResolved(config: any) {
          if (!attrib) return;
          for (const plugin of config.plugins) {
            if (plugin.name.startsWith('vite-plugin-cloudflare:build-output')) delete plugin.buildApp;
          }
        },
        configEnvironment: {
          // Version 2 of the Cloudflare plugin sets every output directory in a post hook.
          order: 'post',
          handler(name: string, config: any) {
            const worker = name !== 'client';
            const [, buildOutput] = (config.build?.outDir ?? '').split(/[\\\\/]\\.cloudflare[\\\\/]output[\\\\/]v1[\\\\/]workers[\\\\/]/);
            return {
              build: {
                ...(attrib && worker ? { outDir: \`${ATTRIB_DIR}/\${buildOutput ?? name}\`, emptyOutDir: true, minify: false } : {}),
                sourcemap: worker,
                rolldownOptions: {
                  ...(attrib && worker
                    ? { output: { preserveModules: true, preserveModulesRoot: '.', entryFileNames: '[name].js', chunkFileNames: '[name].js' } }
                    : {}),
                  devtools: { mode: 'report' },
                },
              },
            };
          },
        },
      },
    ],
  });
};
`;
}

const baseConfig = (appDir) =>
  ['vite.config.ts', 'vite.config.mts', 'vite.config.js', 'vite.config.mjs'].find((f) =>
    fs.existsSync(path.join(appDir, f)),
  );

/** True when the app's shim is not what this version writes: an older one wrote it, or an edit. */
export function shimDiffers(appDir) {
  const file = path.join(appDir, SHIM_FILE);
  const base = baseConfig(appDir);
  return base && fs.existsSync(file) && fs.readFileSync(file, 'utf8') !== viteConfigShim(base);
}

/** Write the shim next to the app's vite config. Returns `{ file, baseConfigFile, existed }`. */
export function writeViteConfigShim(appDir, { force = false } = {}) {
  const base = baseConfig(appDir);
  if (!base) throw new Error(`no vite.config.{ts,mts,js,mjs} in ${appDir}`);
  const file = path.join(appDir, SHIM_FILE);
  const existed = fs.existsSync(file);
  if (!force && shimDiffers(appDir)) {
    throw new Error(
      `${file} is not what this version writes: an older perf-kit wrote it, or it was edited.\n` +
        'Run the same command with --force to replace it.',
    );
  }
  if (!existed || force) fs.writeFileSync(file, viteConfigShim(base));
  return { file, baseConfigFile: base, existed };
}
