# Testing

## Quick Guide

:::tip TLDR
run `just test-update` to run all rust and node.js tests and update snapshots automatically
:::

We have two groups of test suites: one for Rust, and one for Node.js.

:::warning Test principle you should respect

1. When adding new feature with options, always make sure adding related tests in JavaScript side if possible.

Here are some details about how to choose a test technique [details](#how-to-choose-test-technique)
:::

- `just test` for running all tests.
- `just test-update` for running all tests and updating snapshots automatically
- `just test-rust` for running all Rust tests.
- `just test-node` for running all Node.js tests.
- `just test-node-rolldown` for running only Rolldown's Node.js tests.
- `just test-node-rollup` for running only Rollup's tests.

## Concepts

Testing is a crucial part of Rolldown's development process. It helps us ensure the correctness, stability, and performance of the bundler as we add new features and make changes.

Due to the nature of Rolldown being a **bundler**, we prefer integration tests that cover end-to-end scenarios, rather than unit tests that test individual components in isolation. This allows us to verify that the entire bundling process works as expected, from input files to output bundles.

Generally, there are two types of tests we use:

- Data-driven testing: The test runner will look for test cases that follow certain conventions (e.g., folder structure, file naming) and run them automatically. This is the primary way we add new tests.
- Manual testing: For more complex scenarios that cannot be easily expressed with data-driven approaches, we write manual test code that sets up the test environment, runs the bundler with specific options, and verifies the output programmatically.

## Rust

We use Rust's built-in test framework for writing and running tests. Test cases are stored in the `crates/rolldown/tests` folder.

### Data-driven testing

A data-driven test case is a folder that contains a `_config.json` file. The test runner will read the configuration from `_config.json`, bundle the input files, and execute the output files to verify the behavior.

`_config.json` contains the configuration for the test suite. If everything works right, you should be able to have auto-completion while editing `_config.json` due to the [config](https://github.com/rolldown/rolldown/blob/main/.vscode/settings.json#L40-L43).

For all available options, you could refer to

- [Bundler Options](https://github.com/rolldown/rolldown/blob/100c6ee13cef9c50529b8d6425292378ea99eae9/crates/rolldown_common/src/inner_bundler_options/mod.rs#L53)
- [JSON Schema file](https://github.com/rolldown/rolldown/blob/main/crates/rolldown_testing/_config.schema.json)

#### What does data-driven testing do?

- It generates snapshots of the build artifacts, including:
  - Bundled output files
  - Warnings and errors emitted during bundling

- If `_test.mjs` doesn't exist, run the output files in Node.js environment to verify the runtime behavior. You might think of it as running `node --import ./dist/entry1.mjs --import ./dist/entry2.mjs --import ./dist/entry3.mjs --eval ""`.

- Run `_test.mjs` if exists to verify more complex behaviors.

#### Tips

- Snapshots would be updated automatically when you run Rust tests. No extra command is needed.

#### Function-complete data-driven testing

`_config.json` has its limitations, so we also support writing tests with Rust directly. You could refer to

[`crates/rolldown/tests/rolldown/errors/plugin_error`](https://github.com/rolldown/rolldown/blob/86c7aa6557a2bb7eef03133b148b1703f4e21167/crates/rolldown/tests/rolldown/errors/plugin_error)

It basically just replaces the `_config.json` with Rust code that configures the bundler directly. Everything else works the same way as data-driven testing.

#### esbuild

Rolldown also runs tests derived from esbuild's bundler test suite to verify compatibility. These tests are located in `crates/rolldown/tests/esbuild`.

The `scripts` directory contains utilities for managing esbuild tests:

- **`gen-esbuild-tests`** - Generates test cases from esbuild's Go test files.
- **`esbuild-snap-diff`** - Compares Rolldown's output snapshots against esbuild's expected output. It generates diff reports and compatibility statistics, helping track how closely Rolldown's behavior matches esbuild.

  The script generates summary markdown files in `scripts/src/esbuild-tests/snap-diff/summary/` and overall statistics in `scripts/src/esbuild-tests/snap-diff/stats/stats.md`.

Test cases can be skipped by prefixing the folder name with `.` (e.g., `.test_case_name`). Skipped tests must have documented reasons in `scripts/src/esbuild-tests/reasons.ts`.

#### HMR tests

If a test case folder contains any file named `<name>.hmr-<step>.<ext>`, such as `main.hmr-0.js` or `tsconfig.hmr-1.json`, the test runs in HMR mode with a dev engine.

##### HMR edit files

- Files that match the pattern `*.hmr-<step>.*` are called **HMR edit files**.
- These files represent changes to source files. An edit file of a file that does not exist yet adds it.
- The number after `hmr-` is the **step** of the change, counted from 0. For example, `main.hmr-1.js` replaces `main.js` in **step 1**.

##### How the test works

1. All non-HMR files are copied to a temporary directory.
2. The dev engine makes an initial build from these files.
3. A Node.js process runs the output like one browser tab: the **test client** (`crates/rolldown_testing/src/hmr_test_client.rs` and `hmr-client-driver.js`). The client stays alive for all steps.
4. In step 0, the files with `.hmr-0.` overwrite their files in the temporary directory. The engine sends its update to the client as a push. The client walks its module graph like the Vite client, and pulls the code it needs from `DevEngine::render_patch`. Then it applies the hot update.
5. This repeats for step 1, 2, and so on.

The snapshot shows, for each step, the update, each pull of the client (the decoded request and the patch code), and the result of the client.

:::details Example

If the test folder has these files:

- `main.js`
- `sub.js`
- `main.hmr-0.js`
- `sub.hmr-0.js`
- `sub2.hmr-1.js`

The test will go through these steps:

1. **Initial build**: `main.js`, `sub.js`
2. **Step 0**:
   - `main.js` is replaced with `main.hmr-0.js`
   - `sub.js` is replaced with `sub.hmr-0.js`
3. **Step 1**:
   - `main.js` and `sub.js` remain as in step 0
   - `sub2.js` is added using the contents of `sub2.hmr-1.js`

:::

##### Rules for fixtures that run the test client

- Put the checks in a `process.on('beforeExit', ...)` handler of the entry. The client ends after the last step, so the checks see the state after every hot update. Return early when the exit code is not 0, so a failed step shows its own error.
- The process must be able to exit by itself. A timer that keeps running, such as `setInterval`, keeps it alive, and the test fails with "the client did not exit" after a long wait.
- `_test.mjs` and `_test.cjs` are not supported. The test panics when one of them exists.
- A full reload that the client decides on is a test failure, because an executed fixture checks hot updates. A reload that the server asks for (a failed pull, or a Reload answer) is recorded, and the next successful build starts a new client.
- `import()` calls that run at the same time can pull in any order, so the snapshot changes from run to run. Run them one after the other.

With `"expectExecuted": false`, no client runs. The harness then makes one pull for each `Changed` update instead: the pull says that it ran every module of the last full build and holds no factories. The snapshot still shows the patch code.

Options under `dev` in `_config.json` change the steps:

- `fullBuildAfterSteps` — after each listed step, run a full build. When it succeeds, the client reloads onto its output.
- `lostPushSteps` — the client does not get the update of each listed step, as when its connection drops for a moment. Its next pull has an old generation, so the server answers with a catch-up or a Reload.
- `ensureLatestBuildOutputForEachStep` — after each step, wait for the build output to be up to date, so the snapshot shows every build.
- `checkStateParity` (default `true`) — after each step, compare the scan state with a fresh full build of the same files.

### Manual testing

For more complex scenarios that cannot be easily expressed with data-driven approaches, we write manual test code that sets up the test environment, runs the bundler with specific options, and verifies the output programmatically.

Not much to tell here, basically just write normal Rust test code that uses Rolldown to perform bundling and verification.

### test262 Integration Tests

Rolldown integrates the [test262](https://github.com/tc39/test262) test suite to verify ECMAScript specification compliance. Only the test cases under `test/language/module-code` are run because other test cases should be covered on Oxc side.

The git submodule should have been initialized after running `just setup` when setting up the project, but you should also run `just update-submodule` to update the submodule before running the integration tests.

You can run the test262 integration tests with the following command:

```shell
TEST262_FILTER="attribute" cargo test --test integration test262_module_code -- --no-capture
```

- `TEST262_FILTER` allows you to filter tests by name (e.g., `"attribute"`). If you omit this environment variable, all test cases will be run. Note that the result snapshot will not be updated if the environment variable is set.
- The `--no-capture` option displays all test output.

The test cases that are expected to fail are listed in [`crates/rolldown/tests/test262_failures.json`](https://github.com/rolldown/rolldown/blob/main/crates/rolldown/tests/test262_failures.json).

## Node.js

Rolldown uses [Vitest](https://vitest.dev/) for testing the Node.js side code.

Tests located in `packages/rolldown/tests` are used to test Rolldown's Node.js API (i.e. the API of the `rolldown` package published on NPM).

- `just test-node-rolldown` will run rolldown tests.
- `just test-node-rolldown --update` will run tests and update snapshots.

### Data-driven testing

Data-driven tests are located in `packages/rolldown/tests/fixtures`.

A data-driven test case is a folder that contains a `_config.ts` file. The test runner will read the configuration from `_config.ts`, bundle the input files, and verify the output against expected results.

### Manual testing

Not much to tell here either, basically just write normal JavaScript/TypeScript test code that uses Rolldown to perform bundling and verification.

### Run tests of the specific file

To run tests of the specific file, you could use

```shell
just test-node-rolldown test-file-name
```

For example, to run tests in `fixtures.test.ts`, you could use `just test-node-rolldown fixture`.

### Tips

#### Run the specific test

To run specific test, you could use

```shell
just test-node-rolldown -t test-name
```

Names of tests in `fixtures.test.ts` are defined with their folder names. `tests/fixtures/resolve/alias` will has test name `resolve/alias`.

To run the `tests/fixtures/resolve/alias` test, you could use `just test-node-rolldown -t resolve/alias`.

:::info

- `just test-node-rolldown -t aaa bbb` is different from `just test-node-rolldown -t "aaa bbb"`. The former will run tests that either contains `aaa` or `bbb`, while the latter will run tests, whose name contain `aaa bbb`.

- For more advanced usage, please refer to https://vitest.dev/guide/filtering.

:::

## Dev server tests

[`@rolldown/test-dev-server`](https://github.com/rolldown/rolldown/tree/main/packages/test-dev-server) is the test harness for rolldown's **dev engine** — HMR, lazy compilation, and error recovery. Its tests live in `packages/test-dev-server/tests` and come in two suites:

| Suite        | Platform  | What it drives                                                                                                    |
| ------------ | --------- | ----------------------------------------------------------------------------------------------------------------- |
| **browser**  | `browser` | A real Chromium page against an **in-process Vite full-bundle-mode dev server**. Most dev-engine tests live here. |
| **fixtures** | `node`    | A custom dev server building to **disk**, with the built artifact run as a `node` child process.                  |

The browser suite runs on Vite itself (`experimental.bundledDev`), served from the Vite checkout at `vite/` (repo root, a gitignored clone of vitejs/vite `rolldown-canary` rebased onto `main`) with its `rolldown` dependency linked to the workspace's `packages/rolldown`, so the tests exercise the local rolldown binding through the real Vite integration. The architecture and the reasoning behind the harness are captured in the [Dev Server Test Harness design doc](https://github.com/rolldown/rolldown/blob/main/internal-docs/dev-server-test-harness/implementation.md). Read it before changing the harness itself.

### Browser playgrounds

Most dev-engine regressions are tested as **browser playgrounds**, not unit tests. A playground is a tiny app the in-process dev server serves to a real Chromium page, under:

```text
playground/<name>/
```

Each playground normally contains:

```text
dev.config.mjs            # rolldown dev config (browser platform, no dev.port)
index.html                # served at /; its module script tag is the build entry
main.js                   # entry, referenced from index.html
package.json              # workspace member (copy an existing one)
__tests__/<name>.spec.ts  # the spec (stays in source, never copied)
```

Vite discovers the entry from `index.html`'s `<script type="module">` tag (the `input` field in `dev.config.mjs` applies to the node platform only), and lazy compilation is always on in browser runs — full bundle mode forces `devMode.lazy: true`.

The harness discovers the playground from the spec's path, copies it to `playground-temp/<name>/`, starts an in-process dev server on an OS-assigned port, opens a Chromium page, and navigates to it — so **adding a test is a folder plus a spec, with no central registry to edit**.

A spec imports helpers from the `~utils` alias; by the time it runs, the harness has already started the server and navigated `page`:

```ts
import { describe, expect, test } from 'vitest';
import { editFile, page, waitForBuildStable } from '~utils';

describe('<name>', () => {
  test('applies an HMR update', async () => {
    editFile('main.js', (code) => code.replace('hello', 'world'));
    await expect.poll(() => page.textContent('h1')).toBe('world');
  });
});
```

:::warning Synchronize on the server's async work — never sleep
Poll the DOM with `expect.poll`, `await waitForBuildStable()` before a follow-up edit, or wait on a browser log with `untilBrowserLogAfter`. A fixed `sleep` is both flaky and slow.
:::

#### Asserting on Vite's signals

The server and client are Vite's, so specs assert on Vite's own signals:

- **Error overlay**: Vite's `<vite-error-overlay>` custom element renders in a **shadow root**, so `locator(...).textContent()` on the host returns nothing — use the `errorOverlay()` and `errorOverlayText()` helpers from `~utils`.
- **Server logs** (collected into `serverLogs`): `✘ Build error: …`, `hmr update …`, `hmr invalidate …`, `page reload`.
- **Browser logs** (collected into `browserLogs`): `[vite] connected.`, `[vite] hot updated: …`.

#### Building and running

Rebuild once after changing Rust or the dev-server `src/` — the tests import the compiled `dist/`, not the TypeScript source:

```sh
just build-rolldown
pnpm --filter @rolldown/test-dev-server build
```

The browser suite also needs the Vite checkout set up (clone or update vitejs/vite `rolldown-canary` rebased onto `main`, then install + build + link the workspace rolldown into it). A checkout you took over (dirty, or switched to another branch) is built as-is. Re-run the setup after running an install inside the checkout (an install resets the rolldown link):

```sh
just setup-vite
```

Then, from `packages/test-dev-server/tests/`:

```sh
# a single playground
pnpm exec vitest run --config=vitest.config.e2e.mts playground/<name>

# the whole browser suite
pnpm test:browser
```

#### One spec vs. several specs

**Multiple spec files in one playground run concurrently** (file parallelism), each forking its own dev server against the shared `playground-temp/<name>/` copy. That is safe only when the scenarios are **disjoint** — each spec navigates its own DOM and edits only its own files (how `lazy-compilation`'s four specs coexist). When scenarios share one bundle/entry, so that an edit by one would rebuild another spec's page, put them in a **single spec file** instead (why `hmr-full-bundle-mode`'s scenarios are one spec).

Tests in one spec file share a single `page` and run sequentially, so don't let them perturb one another. Keep **edits forward-only** — or restore what they changed, since a later test must not rely on an earlier one's edit being reverted. And **re-acquire element handles after any reload** (`page.locator(...)` / a fresh `page.$`); a reload invalidates the old ones.

Prefer giving each scenario its **own DOM node** so one test's edits can't disturb another's assertions — `hmr-full-bundle-mode` keeps `.app`, `.hmr`, `.hmr-error`, and `.rebuild-error` separate, one per scenario.

#### Cold-start playgrounds

Some lazy-compilation bugs only reproduce on the **first** request to a fresh server. Add `__tests__/serve.ts` so the harness starts the server but does not navigate, letting the spec fire the first request itself:

```ts
import type { DevServerHandle, ServeContext } from '~utils';

export async function serve(ctx: ServeContext): Promise<DevServerHandle> {
  return ctx.createServer();
}
```

### Node fixtures

Use `fixtures/<name>/` plus `fixtures.test.ts` (run with `pnpm test:fixtures`) for the **node** platform — the dev server building to disk and running the built artifact as a `node` child process. Do not add ordinary HMR / lazy / overlay regressions there when a browser playground can cover the behavior.

## Rollup behavior alignment tests

We also aim for behavior alignment with Rollup by running Rollup's own tests against Rolldown.

To achieve this, each test case in `packages/rollup-tests/test` proxies to the corresponding test in the `rollup` git submodule in project root.

The git submodule should have been initialized after running `just setup` when setting up the project, but you should also run `just update-submodule` to update the submodule before running the Rollup tests.

In `/packages/rollup-tests`:

- `just test-node-rollup` will run rollup tests.
- `just test-node-rollup --update` will run and update the tests' status.

To run a specific test, use the `--grep` option with `just test-node-rollup`:

```shell
just test-node-rollup --grep "function"
```

This will run only tests whose names match "function". For more filtering options, see [Mocha's grep documentation](https://mochajs.org/running/cli/#--grep-regexp--g-regexp).

> [!NOTE]
> Some Rollup tests require specific Node.js versions to run. Tests specify a `minNodeVersion` in their `_config.js` file and are automatically skipped when the running Node version is older than required. The number of passed tests will differ unless your Node version is 24 or higher.

## How to choose test technique

Our Rust test infra is powerful enough to cover most of the case of JavaScript (plugin, passing function inside config).
But since JavaScript side user is still our first class user, try to put tests in JavaScript side if possible.
Here are some experience about what test technique you should use.

:::tip TLDR
Add test in JavaScript side if you don't want to wasting time on deciding which way to use.
:::

#### Prefer Rust

1. Test warning or error emitted by rolldown core.
   - [error](https://github.com/rolldown/rolldown/blob/568197a06444809bf44642d88509313ee2735594/crates/rolldown/tests/rolldown/errors/assign_to_import/artifacts.snap?plain=1#L2-L54)
   - [warning](https://github.com/rolldown/rolldown/blob/568197a06444809bf44642d88509313ee2735594/crates/rolldown/tests/rolldown/warnings/eval/artifacts.snap?plain=1#L1-L28)
2. Matrix testing, assume you want to test a suite different [format](https://github.com/rolldown/rolldown/blob/568197a06444809bf44642d88509313ee2735594/crates/rolldown/tests/rolldown/topics/bundler_esm_cjs_tests/4/_config.json?plain=1#L1-L21), with `configVariants` you could do that with only one test.
3. Tests related to linking algorithm(tree shaking, chunk splitting) Those may require a lot of debugging, add test on Rust side could reduce the time of coding-debug-coding work loop.

#### Prefer JavaScript

Any category not mentioned above should put in JavaScript side.
