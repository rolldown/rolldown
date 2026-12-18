import path from 'node:path';
import { performance } from 'node:perf_hooks';
import { version } from '../../../package.json';
import type { InputOptions, RolldownOptions, RolldownOutput } from '../..';
import { rolldown } from '../../api/rolldown';
import { getOnLog } from '../../log/logger';
import { LOG_LEVEL_INFO } from '../../log/logging';
import { OutputAssetImpl } from '../../types/output-asset-impl';
import { OutputChunkImpl } from '../../types/output-chunk-impl';
import { getClearScreenFunction } from '../../utils/clear-screen';
import { loadConfigForCli } from '../../utils/load-config';
import { arraify, noop } from '../../utils/misc';
import { onExit } from '../../utils/signal-exit';
import { styleText } from '../../utils/style-text';
import type { NormalizedCliOptions } from '../arguments/normalize';
import { logger } from '../logger';

export async function bundleWithConfig(
  configPath: string,
  cliOptions: NormalizedCliOptions,
  rawArgs: Record<string, any> = {},
): Promise<void> {
  if (cliOptions.watch) {
    process.env.ROLLUP_WATCH = 'true';
    process.env.ROLLDOWN_WATCH = 'true';
  }

  const config = await loadConfigForCli(configPath, {
    configLoader: cliOptions.configLoader,
    silent: cliOptions.silent,
  });
  // If config is a function, call it with raw command line arguments
  const resolvedConfig = typeof config === 'function' ? await config(rawArgs) : config;

  if (typeof resolvedConfig !== 'object' || resolvedConfig === null) {
    logger.error(
      `Invalid configuration from ${configPath}: expected object or array, got ${resolvedConfig}`,
    );
    process.exit(1);
  }

  // TODO: Could add more validation/diagnostics here to emit a nice error message
  if (cliOptions.watch) {
    await watchInner(resolvedConfig, cliOptions);
  } else {
    await bundleInner(resolvedConfig, cliOptions);
  }
}

export async function bundleWithCliOptions(cliOptions: NormalizedCliOptions): Promise<void> {
  if (cliOptions.output.dir || cliOptions.output.file) {
    const operation = cliOptions.watch ? watchInner : bundleInner;
    await operation({}, cliOptions);
    return;
  }

  if (cliOptions.watch) {
    logger.error('You must specify `output.dir` to use watch mode');
    process.exit(1);
  }

  await using build = await rolldown(mergeInputOptions({}, cliOptions));

  const { output: outputs } = await build.generate(cliOptions.output);

  if (outputs.length === 0) {
    logger.error('No output generated');
    process.exitCode = 1;
    return;
  }

  for (const file of outputs) {
    if (outputs.length > 1) {
      logger.log(`\n${styleText(['cyan', 'bold'], `|→ ${file.fileName}:`)}\n`);
    }
    // Print the code as is, since the logger colors text in backticks.
    // eslint-disable-next-line no-console
    console.log(file.type === 'asset' ? file.source : file.code);
  }
}

async function watchInner(
  config: RolldownOptions | RolldownOptions[],
  cliOptions: NormalizedCliOptions,
) {
  let normalizedConfig = arraify(config).map((option) => {
    return {
      ...mergeInputOptions(option, cliOptions),
      output: arraify(option.output || {}).map((output) => {
        return {
          ...output,
          ...cliOptions.output,
        };
      }),
    };
  });
  const { watch: rolldownWatch } = await import('../../api/watch');
  const watcher = rolldownWatch(normalizedConfig);

  onExit((code: number | null | undefined, signal: NodeJS.Signals | null) => {
    // A normal exit cannot wait for the close. The WASI binding has also stopped its threads by
    // now, so calling into it can hang the process.
    if (!signal) return;
    Promise.resolve(watcher.close()).finally(() => {
      process.exit(typeof code === 'number' ? code : 0);
    });
    return true;
  });

  const changedFile: string[] = [];
  watcher.on('change', (id, event) => {
    if (event.event === 'update') {
      changedFile.push(id);
    }
  });

  const { silent } = cliOptions;
  const clearScreen = silent ? undefined : getClearScreenFunction(normalizedConfig);
  watcher.on('event', async (event) => {
    switch (event.code) {
      case 'START':
        clearScreen?.();
        break;

      case 'BUNDLE_START':
        if (!silent && changedFile.length > 0) {
          logger.log(
            `Found ${styleText(
              'bold',
              changedFile.map(relativeId).join(', '),
            )} changed, rebuilding...`,
          );
        }
        changedFile.length = 0;
        break;

      case 'BUNDLE_END':
        await event.result.close();
        if (silent) break;
        logger.success(
          `Rebuilt ${styleText('bold', relativeId(event.output[0]))} in ${styleText(
            'green',
            ms(event.duration),
          )}.`,
        );
        break;

      case 'ERROR':
        logger.error(event.error);
        await event.result.close();
        break;

      case 'END':
        if (!silent) logger.log('waiting for changes...');
        break;

      default:
        break;
    }
  });
}

async function bundleInner(
  config: RolldownOptions | RolldownOptions[],
  cliOptions: NormalizedCliOptions,
) {
  const startTime = performance.now();

  const collectedEntries: OutputEntry[][] = [];

  const configList = arraify(config);
  for (const config of configList) {
    const outputList = arraify(config.output || {});
    const build = await rolldown(mergeInputOptions(config, cliOptions));
    try {
      for (const output of outputList) {
        // Extract lightweight `{ type, fileName, size }` metadata immediately and drop
        // the `RolldownOutput` reference so N-API output wrappers do not accumulate.
        const bundleOutput = await build.write({
          ...output,
          ...cliOptions.output,
        });
        collectedEntries.push(collectOutputEntries(bundleOutput.output));
      }
    } finally {
      await build.close();
    }
  }

  if (cliOptions.silent) return;

  for (const outputEntries of collectedEntries) {
    const outputLayoutSizes = collectOutputLayoutAdjustmentSizes(outputEntries);
    printOutputEntries(outputEntries, outputLayoutSizes, '<DIR>');
  }
  logger.log(``);

  const endTime = performance.now();
  const duration = endTime - startTime;
  // If the build time is more than 1s, we should display it in seconds.

  logger.success(`rolldown v${version} Finished in ${styleText('green', ms(duration))}`);
}

function mergeInputOptions<T extends InputOptions>(config: T, cliOptions: NormalizedCliOptions): T {
  const options = { ...config, ...cliOptions.input };
  return cliOptions.silent ? withoutLogPrinting(options) : options;
}

// For `--silent`: every log still reaches plugins' `onLog` hooks and the config's `onLog` and
// `onwarn`, only the final printing is dropped. Rollup's CLI builds its options the same way.
// See internal-docs/cli/implementation.md.
function withoutLogPrinting<T extends InputOptions>(options: T): T {
  const onLog = getOnLog(options, options.logLevel || LOG_LEVEL_INFO, noop);
  return { ...options, onLog: (level, log) => onLog(level, log), onwarn: undefined };
}

type ChunkType = 'chunk' | 'asset';
type OutputEntry = {
  type: ChunkType;
  fileName: string;
  size: number;
};

function collectOutputEntries(output: RolldownOutput['output']): OutputEntry[] {
  return output.map((chunk) => ({
    type: chunk.type,
    fileName: chunk.fileName,
    // Fetching code or source here copies the entire output into JS. See internal-docs/cli/implementation.md.
    size:
      chunk instanceof OutputChunkImpl || chunk instanceof OutputAssetImpl
        ? chunk.getContentByteLength()
        : Buffer.byteLength(chunk.type === 'chunk' ? chunk.code : chunk.source),
  }));
}

function collectOutputLayoutAdjustmentSizes(entries: OutputEntry[]) {
  let longest = 0;
  let biggestSize = 0;
  for (const entry of entries) {
    if (entry.fileName.length > longest) {
      longest = entry.fileName.length;
    }
    if (entry.size > biggestSize) {
      biggestSize = entry.size;
    }
  }

  const sizePad = displaySize(biggestSize).length;

  return {
    longest,
    biggestSize,
    sizePad,
  };
}

function displaySize(bytes: number) {
  const scaled = Math.floor((bytes + 5) / 10);
  const frac = String(scaled % 100).padStart(2, '0');
  let whole = String(Math.floor(scaled / 100));
  if (whole.length > 3) {
    let grouped = '';
    let i = whole.length;
    while (i > 3) {
      grouped = ',' + whole.slice(i - 3, i) + grouped;
      i -= 3;
    }
    whole = whole.slice(0, i) + grouped;
  }
  return `${whole}.${frac} kB`;
}

const CHUNK_GROUPS = [
  { type: 'asset', color: 'green' },
  { type: 'chunk', color: 'cyan' },
] satisfies { type: ChunkType; color: 'green' | 'cyan' }[];

function printOutputEntries(
  entries: OutputEntry[],
  sizeAdjustment: ReturnType<typeof collectOutputLayoutAdjustmentSizes>,
  distPath: string,
) {
  for (const group of CHUNK_GROUPS) {
    const filtered = entries.filter((e) => e.type === group.type);
    if (!filtered.length) {
      continue;
    }
    for (const entry of filtered.sort((a, z) => a.size - z.size)) {
      // output format: `path/to/xxx type | size: y.yy kB`
      let log = styleText('dim', withTrailingSlash(distPath));
      log += styleText(group.color, entry.fileName.padEnd(sizeAdjustment.longest + 2));
      log += styleText('dim', entry.type);
      log += styleText(
        'dim',
        ` │ size: ${displaySize(entry.size).padStart(sizeAdjustment.sizePad)}`,
      );
      logger.log(log);
    }
  }
}

function withTrailingSlash(path: string): string {
  if (path[path.length - 1] !== '/') {
    return `${path}/`;
  }
  return path;
}

function ms(duration: number) {
  return duration < 1000 ? `${duration.toFixed(2)} ms` : `${(duration / 1000).toFixed(2)} s`;
}

function relativeId(id: string): string {
  if (!path.isAbsolute(id)) return id;
  return path.relative(path.resolve(), id);
}
