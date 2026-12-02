import process from 'node:process';
import { version } from '../../package.json';
import { parseCliArguments } from './arguments';
import { showHelp } from './commands/help';
import { logger } from './logger';
import { checkNodeVersion } from './version-check';

if (!checkNodeVersion(process.versions.node)) {
  logger.warn(
    `You are using Node.js ${process.versions.node}. ` +
      `Rolldown requires Node.js version 20.19+ or 22.12+. ` +
      `Please upgrade your Node.js version.`,
  );
}

async function main() {
  const { rawArgs, ...cliOptions } = parseCliArguments();
  // Process --environment flag
  if (cliOptions.environment) {
    const environment = Array.isArray(cliOptions.environment)
      ? cliOptions.environment
      : [cliOptions.environment];

    for (const argument of environment) {
      for (const pair of argument.split(',')) {
        const [key, ...value] = pair.split(':');
        process.env[key] = value.length === 0 ? String(true) : value.join(':');
      }
    }
  }

  if (cliOptions.help) {
    showHelp();
    return;
  }

  if (cliOptions.version) {
    logger.log(`rolldown v${version}`);
    return;
  }

  // Binding-backed modules read runtime environment variables during module initialization.
  const { bundleWithCliOptions, bundleWithConfig } = await import('./commands/bundle');

  if (cliOptions.config || cliOptions.config === '') {
    await bundleWithConfig(cliOptions.config, cliOptions, rawArgs);
  } else if ('input' in cliOptions.input) {
    // If input is specified, we will bundle with the input options
    await bundleWithCliOptions(cliOptions);
  } else {
    showHelp();
    return;
  }

  if (!cliOptions.watch) {
    // Once nothing is left to run, exit without Node's environment teardown, which would first
    // free the bundler's caches on this thread.
    process.once('beforeExit', () => process.exit());
  }
}

main().catch((err: unknown) => {
  logger.error(err);
  process.exit(1);
});
