import cac from 'cac';
import { isFastValidCliOptions } from '../../utils/validate-option-fast.ts';
import type { InputOptions } from '../../options/input-options.ts';
import type { OutputOptions } from '../../options/output-options.ts';
import type { ConfigLoader } from '../../utils/load-config.ts';
import { logger } from '../logger.ts';
import { alias, type CliOptions } from './alias.ts';
import type { NormalizedCliOptions } from './normalize.ts';
import { camelCaseToKebabCase } from './utils.ts';

declare const __CLI_SCHEMA_INFO__:
  | Record<string, { type: string; description?: string }>
  | undefined;
declare const __INPUT_CLI_KEYS__: string[] | undefined;
declare const __OUTPUT_CLI_KEYS__: string[] | undefined;

const reservedKeys = new Set(['help', 'version', 'config', 'watch', 'environment', 'configLoader']);

let cachedSchemaInfo: Record<string, { type: string; description?: string }> | undefined;
let cachedKnownKeys: Set<string> | undefined;
let cachedObjectSchemaKeys: string[] | undefined;
let cachedInputKeys: Set<string> | undefined;
let cachedOutputKeys: Set<string> | undefined;

const shortAliases = new Set<string>();
for (const config of Object.values(alias)) {
  if (config?.abbreviation) {
    shortAliases.add(config.abbreviation);
  }
}

async function ensureSchemaMeta() {
  if (!cachedSchemaInfo) {
    if (typeof __CLI_SCHEMA_INFO__ !== 'undefined') {
      cachedSchemaInfo = __CLI_SCHEMA_INFO__;
    } else {
      const { getCliSchemaInfo } = await import('../../utils/validator.ts');
      cachedSchemaInfo = getCliSchemaInfo();
    }
    cachedKnownKeys = new Set(Object.keys(cachedSchemaInfo));
    cachedObjectSchemaKeys = [];
    for (const [key, info] of Object.entries(cachedSchemaInfo)) {
      const dotIdx = key.indexOf('.');
      if (dotIdx > 0) {
        cachedKnownKeys.add(key.substring(0, dotIdx));
      }
      if (info.type === 'object') {
        cachedObjectSchemaKeys.push(key);
      }
    }
  }
  return {
    schemaInfo: cachedSchemaInfo,
    knownKeys: cachedKnownKeys!,
    objectSchemaKeys: cachedObjectSchemaKeys!,
  };
}

async function ensureCliKeySets() {
  if (!cachedInputKeys || !cachedOutputKeys) {
    if (typeof __INPUT_CLI_KEYS__ !== 'undefined' && typeof __OUTPUT_CLI_KEYS__ !== 'undefined') {
      cachedInputKeys = new Set(__INPUT_CLI_KEYS__);
      cachedOutputKeys = new Set(__OUTPUT_CLI_KEYS__);
    } else {
      const { getInputCliKeys, getOutputCliKeys } = await import('../../utils/validator.ts');
      cachedInputKeys = new Set(getInputCliKeys());
      cachedOutputKeys = new Set(getOutputCliKeys());
    }
  }
  return { keysOfInput: cachedInputKeys, keysOfOutput: cachedOutputKeys };
}

function kebabToCamelCase(input: string) {
  if (!input.includes('-')) return input;
  return input.replaceAll(/([a-z])-([a-z])/g, (_, p1, p2) => {
    return p1 + p2.toUpperCase();
  });
}

function camelizeNestedKeys(value: Record<string, any>): Record<string, any> {
  const result: Record<string, any> = {};

  for (const [key, nestedValue] of Object.entries(value)) {
    if (Array.isArray(nestedValue)) {
      result[kebabToCamelCase(key)] = nestedValue;
    } else if (nestedValue && typeof nestedValue === 'object') {
      result[kebabToCamelCase(key)] = camelizeNestedKeys(nestedValue as Record<string, any>);
    } else {
      result[kebabToCamelCase(key)] = nestedValue;
    }
  }

  return result;
}

export async function parseCliArgumentsAsync(): Promise<
  NormalizedCliOptions & {
    rawArgs: Record<string, any>;
  }
> {
  if (
    process.argv.length === 4 &&
    (process.argv[2] === '-c' || process.argv[2] === '--config') &&
    process.argv[3].length > 0 &&
    !process.argv[3].startsWith('-')
  ) {
    const config = process.argv[3];
    return {
      input: {} as InputOptions,
      output: {} as OutputOptions,
      help: false,
      version: false,
      watch: false,
      config,
      rawArgs: { config },
    };
  }
  const { schemaInfo, knownKeys, objectSchemaKeys } = await ensureSchemaMeta();
  const cli = cac('rolldown');

  for (const [key, info] of Object.entries(schemaInfo)) {
    if (info.type === 'never') continue;
    const config = alias[key as keyof typeof alias];

    let rawName = '';
    if (config?.abbreviation) rawName += `-${config.abbreviation}, `;

    if (config?.reverse) {
      rawName += `--no-${key}`;
    } else {
      rawName += `--${key}`;
    }

    if (info.type !== 'boolean' && !config?.reverse) {
      if (config?.requireValue) {
        rawName += ` <${config?.hint ?? key}>`;
      } else {
        rawName += ` [${config?.hint ?? key}]`;
      }
    }

    cli.option(rawName, info.description ?? config?.description ?? '');
  }

  let parsedInput: string[] = [];
  let parsedOptions: Record<string, any> = {};

  const cmd = cli.command('[...input]', '');
  cmd.allowUnknownOptions();
  cmd.ignoreOptionDefaultValue();

  cmd.action((input: string[], opts: Record<string, any>) => {
    parsedInput = input;
    parsedOptions = opts;
  });

  try {
    cli.parse(process.argv, { run: true });
  } catch (err: any) {
    if (err?.name === 'CACError') {
      const match = err.message.match(/option `(.+?)` value is missing/);
      if (match) {
        const optName = match[1].replace(/ [<[].*/, '').replace(/^-\w, /, '');
        logger.error(`Option \`${optName}\` requires a value but none was provided.`);
      } else {
        logger.error(err.message);
      }
      process.exit(1);
    }
    throw err;
  }

  parsedInput.push(...parsedOptions['--']);
  delete parsedOptions['--'];

  for (const short of shortAliases) {
    delete parsedOptions[short];
  }

  const unknownKeys = Object.keys(parsedOptions).filter((k) => !knownKeys.has(k));

  if (unknownKeys.length > 0) {
    unknownKeys.sort();
    const single = unknownKeys.length === 1;
    logger.warn(
      `Option \`${unknownKeys.join(',')}\` ${single ? 'is' : 'are'} unrecognized. ` +
        `We will ignore ${single ? 'this' : 'those'} option${single ? '' : 's'}.`,
    );
  }

  parsedOptions = camelizeNestedKeys(parsedOptions);
  const rawArgs: Record<string, any> = { ...parsedOptions };

  for (const key of unknownKeys) {
    delete parsedOptions[key];
  }

  for (const [key, value] of Object.entries(parsedOptions)) {
    const type = schemaInfo[key]?.type;
    if (Array.isArray(value)) {
      if (type !== 'array' && type !== 'object') {
        parsedOptions[key] = value[value.length - 1];
      }
    } else if (type === 'array' && typeof value === 'string') {
      parsedOptions[key] = [value];
    }
  }

  if (Object.keys(parsedOptions).length > 0) {
    for (const schemaKey of objectSchemaKeys) {
      const parts = schemaKey.split('.');
      let parent: any = parsedOptions;
      for (let i = 0; i < parts.length - 1; i++) {
        parent = parent?.[parts[i]];
      }
      const leafKey = parts[parts.length - 1];
      const value = parent?.[leafKey];
      if (value === undefined) continue;

      const values = Array.isArray(value) ? value : [value];
      if (typeof values[0] !== 'string') continue;

      let usedDeprecatedSyntax = false;
      const result: Record<string, string> = {};
      for (const v of values) {
        for (const pair of String(v).split(',')) {
          const colonIdx = pair.indexOf(':');
          const eqIdx = pair.indexOf('=');
          let k: string;
          let val: string;
          if (colonIdx > 0 && (eqIdx === -1 || colonIdx < eqIdx)) {
            k = pair.slice(0, colonIdx);
            val = pair.slice(colonIdx + 1);
          } else if (eqIdx > 0) {
            k = pair.slice(0, eqIdx);
            val = pair.slice(eqIdx + 1);
            usedDeprecatedSyntax = true;
          } else {
            continue;
          }
          result[k] = val;
        }
      }
      if (usedDeprecatedSyntax) {
        const optionName = camelCaseToKebabCase(schemaKey);
        logger.warn(
          `Using \`key=value\` syntax for \`--${optionName}\` is deprecated. Use \`key:value\` instead.`,
        );
      }
      parent[leafKey] = result;
    }
  }

  const normalizedOptions = await normalizeCliOptionsAsync(
    parsedOptions as CliOptions,
    parsedInput,
  );
  return { ...normalizedOptions, rawArgs };
}

async function normalizeCliOptionsAsync(
  cliOptions: CliOptions,
  positionals: string[],
): Promise<NormalizedCliOptions> {
  let options: CliOptions;
  if (isFastValidCliOptions(cliOptions as Record<string, unknown>)) {
    options = cliOptions;
  } else {
    const { validateCliOptions } = await import('../../utils/validator.ts');
    const [data, errors] = validateCliOptions<CliOptions>(cliOptions);
    if (errors?.length) {
      errors.forEach((error) => {
        logger.error(`${error}. You can use \`rolldown -h\` to see the help.`);
      });
      process.exit(1);
    }
    options = data ?? ({} as CliOptions);
  }

  const result = {
    input: {} as InputOptions,
    output: {} as OutputOptions,
    help: options.help ?? false,
    version: options.version ?? false,
    watch: options.watch ?? false,
  } as NormalizedCliOptions;

  if (typeof options.config === 'string') {
    result.config = options.config;
  } else if (options.config === true) {
    result.config = '';
  }

  if (options.environment !== undefined) {
    result.environment = options.environment;
  }

  if (options.configLoader !== undefined) {
    result.configLoader = options.configLoader as ConfigLoader;
  }

  const { keysOfInput, keysOfOutput } = await ensureCliKeySets();

  for (const [key, value] of Object.entries(options)) {
    if (keysOfInput.has(key)) {
      (result.input as Record<string, unknown>)[key] = value;
    } else if (keysOfOutput.has(key)) {
      (result.output as Record<string, unknown>)[key] = value;
    } else if (!reservedKeys.has(key)) {
      logger.error(`Unknown option: ${key}`);
      process.exit(1);
    }
  }

  if (!result.config && positionals.length > 0) {
    if (result.input.input !== undefined && !result.help && !result.version) {
      logger.error('Either use --input, or pass input path as argument');
      process.exit(1);
    }
    result.input.input = positionals;
  }

  return result;
}
