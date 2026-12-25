import fs from 'node:fs';
import path from 'node:path';
import { styleText } from 'node:util';
import { x } from 'tinyexec';
import { parseDocument } from 'yaml';

const VITE_DIR = path.resolve(import.meta.dirname, '../../vite');
const REPO_PATH = path.resolve(import.meta.dirname, './repo');
const ROLLDOWN_DIR = path.resolve(import.meta.dirname, '../rolldown');
const ROLLDOWN_OVERRIDE = `link:${ROLLDOWN_DIR}`;

function printTitle(title: string) {
  console.info(styleText(['cyan', 'bold'], title));
}

async function runCmdAndPipe(title: string, cmdOptions: Parameters<typeof x>): Promise<boolean> {
  printTitle(title);
  console.info('------------------------');
  const proc = x(...cmdOptions);
  proc.process?.stdout?.pipe(process.stdout);
  proc.process?.stderr?.pipe(process.stderr);
  const result = await proc;
  console.info('------------------------');
  if (result.exitCode !== 0) {
    console.error(
      styleText(
        'red',
        `${styleText('bold', 'Failed to execute command:')} ${
          [cmdOptions[0]].concat(cmdOptions[1] ?? []).join(' ')
        }`,
      ),
    );
    return true;
  }
  return false;
}

async function runCmdAndPipeOrExit(title: string, cmdOptions: Parameters<typeof x>): Promise<void> {
  const failed = await runCmdAndPipe(title, cmdOptions);
  if (failed) {
    process.exit(1);
  }
}

// `vp run` puts Rolldown's pnpm first in PATH, and it can be too old for Vite's config.
// `vp exec` picks the version that Vite pins.
function vitePnpm(...args: string[]): Parameters<typeof x> {
  return ['vp', ['exec', 'pnpm', ...args], { nodeOptions: { cwd: REPO_PATH } }];
}

fs.rmSync(REPO_PATH, { recursive: true, force: true });

// Reuse the shared `vite/` checkout at the repo root, prepared by
// `just setup-vite` (the latest `rolldown-canary` rebased onto the latest
// `main`), the same code the dev-server tests run on. Setup happens only
// there, never here, so the checkout and the dev-server's built vite dist
// cannot drift apart. The tests run on a throwaway LOCAL clone of the
// checkout, never on the checkout itself: this suite edits tracked files
// (pnpm overrides) and the checkout must stay unpatched. The clone shares
// objects via hardlinks, so it needs no network.
if (!fs.existsSync(path.join(VITE_DIR, 'package.json'))) {
  console.error(
    styleText(['red', 'bold'], `Vite checkout not found at ${VITE_DIR}. Run \`just setup-vite\` first.`),
  );
  process.exit(1);
}
await runCmdAndPipeOrExit(
  '# Cloning the local vite checkout...',
  ['git', ['clone', VITE_DIR, REPO_PATH]],
);

// Write the `rolldown` override ourselves: Vite no longer carries a
// `rolldown: $rolldown` line for us to rewrite. A document edit keeps
// comments and survives any YAML formatting Vite picks.
printTitle('# Updating pnpm-workspace.yaml to link to local rolldown...');
const pnpmWorkspace = path.resolve(REPO_PATH, 'pnpm-workspace.yaml');
const workspaceDoc = parseDocument(fs.readFileSync(pnpmWorkspace, 'utf-8'));
workspaceDoc.setIn(['overrides', 'rolldown'], ROLLDOWN_OVERRIDE);
const newPnpmWorkspaceYaml = workspaceDoc.toString();
if (parseDocument(newPnpmWorkspaceYaml).getIn(['overrides', 'rolldown']) !== ROLLDOWN_OVERRIDE) {
  console.error(
    styleText(['red', 'bold'], `Failed to set \`overrides.rolldown: ${ROLLDOWN_OVERRIDE}\` in ${pnpmWorkspace}`),
  );
  process.exit(1);
}
fs.writeFileSync(pnpmWorkspace, newPnpmWorkspaceYaml, 'utf-8');

await runCmdAndPipeOrExit(
  '# Running `pnpm install`...',
  vitePnpm('install', '--no-frozen-lockfile'),
);

// Fail when the clone does not resolve the workspace rolldown, so the suites
// never silently test an npm release again.
printTitle('# Checking that vite resolves the workspace rolldown...');
const resolveResult = await x(
  process.execPath,
  ['-e', "console.log(require('fs').realpathSync(require.resolve('rolldown/package.json')))"],
  { nodeOptions: { cwd: path.join(REPO_PATH, 'packages/vite') } },
);
const resolvedRolldownPkg = resolveResult.stdout.trim();
const expectedRolldownPkg = fs.realpathSync(path.join(ROLLDOWN_DIR, 'package.json'));
if (resolveResult.exitCode !== 0 || resolvedRolldownPkg !== expectedRolldownPkg) {
  console.error(
    styleText(
      ['red', 'bold'],
      `vite resolves rolldown to ${resolvedRolldownPkg || resolveResult.stderr.trim()}, expected ${expectedRolldownPkg}`,
    ),
  );
  process.exit(1);
}
const { version: rolldownVersion } = JSON.parse(fs.readFileSync(resolvedRolldownPkg, 'utf-8'));
console.info(`vite resolves rolldown ${rolldownVersion} at ${resolvedRolldownPkg}`);

await runCmdAndPipeOrExit(
  '# Running `pnpm exec playwright install chromium`...',
  vitePnpm('exec', 'playwright', 'install', 'chromium'),
);
await runCmdAndPipeOrExit(
  '# Running `pnpm run build`...',
  vitePnpm('run', 'build'),
);

// Remove VITE_PLUS_* env vars to prevent leaking into loadEnv() test snapshots
for (const key of Object.keys(process.env)) {
  if (key.startsWith('VITE_PLUS_')) {
    delete process.env[key];
  }
}

const failed = []

const failedTestUnit = await runCmdAndPipe(
  '# Running `pnpm test-unit`...',
  vitePnpm('run', 'test-unit'),
);
if (failedTestUnit) failed.push('test-unit');

const failedTestServe = await runCmdAndPipe(
  '# Running `pnpm test-serve`...',
  vitePnpm('run', 'test-serve'),
);
if (failedTestServe) failed.push('test-serve');

const failedTestServeBundled = await runCmdAndPipe(
  '# Running `pnpm test-serve-bundled`...',
  vitePnpm('run', 'test-serve-bundled'),
);
if (failedTestServeBundled) failed.push('test-serve-bundled');

const failedTestBuild = await runCmdAndPipe(
  '# Running `pnpm test-build`...',
  vitePnpm('run', 'test-build'),
);
if (failedTestBuild) failed.push('test-build');

if (failed.length > 0) {
  console.error(styleText(['red', 'bold'], 'The following test suites failed:'));
  failed.forEach(test => console.error(styleText('red', ` - ${test}`)));
  process.exit(1);
}
