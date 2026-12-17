/**
 * @typedef {import('../src/rollup/types').RollupError} RollupError
 * @typedef {import('../src/rollup/types').RollupLog} RollupLog
 * @typedef {import('../src/rollup/types').LogLevel} LogLevel
 * @typedef {import('../src/rollup/types').Plugin} Plugin
 * @typedef {import('./types').TestConfigBase} TestConfigBase
 */

const assert = require('node:assert/strict');
const {
	closeSync,
	fsyncSync,
	openSync,
	readdirSync,
	renameSync,
	unlinkSync,
	rmSync,
	writeFileSync,
	writeSync
} = require('node:fs');
const { basename, join } = require('node:path');
const { platform, version } = require('node:process');
// const { Parser } = require('acorn');
// const { importAssertions } = require('acorn-import-assertions');
const fixturify = require('fixturify');

if (!globalThis.defineTest) {
	globalThis.defineTest = config => config;
}

/**
 * @param {number} ms
 * @returns {Promise<void>}
 */
exports.wait = function wait(ms) {
	return new Promise(fulfil => {
		setTimeout(fulfil, ms);
	});
};

function normalizeError(error, locExpected) {
	if (!error) {
		throw new Error(`Expected an error but got ${JSON.stringify(error)}`);
	}
	if (!error.code) {
		return error;
	}

	const clone = { ...error, message: error.message };
	delete clone.stack;
	delete clone.toString;
	delete clone.frame;
	delete clone.kind; // Rolldown specific
	if (clone.message) {
		clone.message = '[message]';
	}

	if (locExpected) {
		// Normalize position values since SWC and Oxc may report different locations
		if (clone.pos !== undefined) {
			clone.pos = '[pos]'
		}
		if (clone.loc?.line !== undefined) {
			clone.loc.line = '[line]';
		}
		if (clone.loc?.column !== undefined) {
			clone.loc.column = '[column]';
		}
	} else {
		// It is fine to have location info even if Rollup doesn't expect it
		delete clone.pos;
		delete clone.loc;
	}

	if (clone.watchFiles) {
		clone.watchFiles.sort();
	}
	if (clone.cause) {
		clone.cause = normalizeError(clone.cause, false);
	}
	if (clone.code === 'PLUGIN_ERROR') {
		// binding is not set for native errors, so it is removed from expected errors
		// but binding is set for errors created on JS side
		delete clone.binding;
	}
	if (clone.code === 'SOURCEMAP_BROKEN') {
		// Rolldown attaches the module id to this warning, but Rollup's
		// `logSourcemapBroken` is emitted at chunk-collapse time and carries no id.
		delete clone.id;
	}
	if (clone.code === 'FILE_NOT_FOUND') {
		// Rolldown points at the module containing the `import.meta.ROLLUP_FILE_URL_*` access,
		// but Rollup's `logFileNotFound` is thrown from the plugin driver and carries no id.
		delete clone.id;
	}
	if (clone.code === 'NON_EXTERNAL_SOURCE_PHASE_IMPORT' || clone.code === 'SOURCE_PHASE_FORMAT_UNSUPPORTED') {
		// Rolldown attaches the id of the importer to these errors, but Rollup's carry no id.
		delete clone.id;
	}
	for (const key in clone) {
		if (clone[key] === undefined) {
			delete clone[key];
		}
	}
	return clone;
}

// map these Rollup error codes to PARSE_ERROR as Rolldown uses PARSE_ERROR for these
const parseErrorRollupErrorCodes = new Set([
	'DUPLICATE_ARGUMENT_NAME',
	'DUPLICATE_EXPORT',
	'REDECLARATION_ERROR',
]);

function normalizeExpectedError(error) {
	if (!error) {
		throw new Error(`Expected an error but got ${JSON.stringify(error)}`);
	}
	const clone = { ...error, message: error.message };
	delete clone.frame;
	delete clone.watchFiles;
	delete clone.url;
	if (clone.code !== 'SHIMMED_EXPORT') delete clone.binding;
	if (parseErrorRollupErrorCodes.has(clone.code)) {
		clone.code = 'PARSE_ERROR';
	}
	if (clone.message) {
		clone.message = '[message]';
	}
	delete clone.originalMessage

	// Normalize position values since SWC and Oxc may report different locations
	if (clone.pos === undefined) {
		delete clone.pos;
	} else {
		clone.pos = '[pos]';
	}
	if (clone.loc?.line !== undefined) {
		clone.loc.line = '[line]';
	}
	if (clone.loc?.column !== undefined) {
		clone.loc.column = '[column]';
	}

	if (clone.cause) {
		clone.cause = normalizeExpectedError(clone.cause);
	}
	return clone;
}

/**
 * @param {RollupError} actual
 * @param {RollupError} expected
 */
exports.compareError = function compareError(actual, expected) {
	expected = normalizeExpectedError(expected);
	const locExpected = !!expected.loc;
	if (actual.errors) {
		const actuals = actual.errors.map(error => {
			if (error instanceof assert.AssertionError) throw error;
			return normalizeError(error, locExpected);
		});
		const assertErrors = [];
		try {
			assert.ok(actuals.some(actual => {
				try {
					assert.deepEqual(actual, expected);
				} catch (e) {
					assertErrors.push(e);
					return false;
				}
				return true;
			}));
		} catch (error) {
			console.log('Assert errors:', assertErrors);
			console.log('Actual errors:', JSON.stringify(actuals));
			console.log('Expected error:', JSON.stringify(expected));
			throw error;
		}
		return;
	}

	actual = normalizeError(actual, locExpected);
	try {
		assert.deepEqual(actual, expected);
	} catch (error) {
		console.log('Actual error:', JSON.stringify(actual));
		console.log('Expected error:', JSON.stringify(expected));
		throw error;
	}
};

/**
 * @param {(RollupLog & {level: LogLevel})[]} actual
 * @param {(RollupLog & {level: LogLevel})[]} expected
 */
exports.compareLogs = function compareLogs(actual, expected) {
	const sortedExpected = expected.sort(sortLogs)
		.map(warning => normalizeExpectedError(warning));
	const sortedActual = actual.sort(sortLogs)
		.map((e, idx) => normalizeError(e, !!sortedExpected[idx]?.loc));
	try {
		assert.deepEqual(sortedActual, sortedExpected);
	} catch (error) {
		console.log('Actual logs:', JSON.stringify(sortedActual));
		console.log('Expected logs:', JSON.stringify(sortedExpected));
		throw error;
	}
};

/**
 * @param {RollupLog} a
 * @param {RollupLog} b
 */
function sortLogs(a, b) {
	const aStr = JSON.stringify([a.level, a.code]);
	const bStr = JSON.stringify([b.level, b.code]);
	return aStr === bStr ? 0 : aStr < bStr ? -1 : 1;
}

/**
 * @param {string} stringValue
 */
function outdent(stringValue) {
	return stringValue.slice(1).replace(/^\t+/gm, '').replace(/\s+$/gm, '').trim();
}

exports.outdent = outdent;

exports.executeBundle = async function executeBundle(bundle, require) {
	const {
		output: [cjs]
	} = await bundle.generate({
		exports: 'auto',
		format: 'cjs'
	});
	const wrapper = new Function('module', 'exports', 'require', cjs.code);
	const module = { exports: {} };
	wrapper(module, module.exports, require);
	return module.exports;
};

/**
 * @param {Iterable<[string, any]>} entries
 * @returns {Record<string, any>}
 */
exports.getObject = function getObject(entries) {
	const object = {};
	for (const [key, value] of entries) {
		object[key] = value;
	}
	return object;
};

/**
 * @param {Record<string, string>} modules
 * @returns {Plugin}
 */
exports.loader = function loader(modules) {
	modules = Object.assign(Object.create(null), modules);
	return {
		name: 'test-plugin-loader',
		resolveId(id) {
			return id in modules ? id : null;
		},
		load(id) {
			return modules[id];
		}
	};
};

exports.normaliseOutput = function normaliseOutput(code) {
	return code.toString().trim().replace(/\r\n/g, '\n');
};

/**
 * @template {TestConfigBase} C
 * @param {string} suiteName
 * @param {string} samplesDirectory
 * @param {(directory: string, config: C) => void} runTest
 * @param {() => void | Promise<void>} [onTeardown]
 */
function runTestSuiteWithSamples(suiteName, samplesDirectory, runTest, onTeardown) {
	describe(suiteName, () => runSamples(samplesDirectory, runTest, onTeardown));
}

// You can run only or skip certain kinds of tests by appending .only or .skip
/**
 * @template {TestConfigBase} C
 * @param {string} suiteName
 * @param {string} samplesDirectory
 * @param {(directory: string, config: C) => void} runTest
 * @param {() => void | Promise<void>} onTeardown
 */
runTestSuiteWithSamples.only = function (suiteName, samplesDirectory, runTest, onTeardown) {
	describe.only(suiteName, () => runSamples(samplesDirectory, runTest, onTeardown));
};

/**
 * @param {string} suiteName
 */
runTestSuiteWithSamples.skip = function (suiteName) {
	describe.skip(suiteName, () => {});
};

exports.runTestSuiteWithSamples = runTestSuiteWithSamples;

/**
 * @template {TestConfigBase} C
 * @param {string} samplesDirectory
 * @param {(directory: string, config: C) => void} runTest
 * @param {Mocha.Func} onTeardown
 */
function runSamples(samplesDirectory, runTest, onTeardown) {
	if (onTeardown) {
		afterEach(onTeardown);
	}

	for (const fileName of readdirSync(samplesDirectory)
		.filter(name => name[0] !== '.')
		.sort()) {
		runTestsInDirectory(join(samplesDirectory, fileName), runTest);
	}
}

/**
 * @template {TestConfigBase} C
 * @param {string} directory
 * @param {(directory: string, config: C) => void} runTest
 */
function runTestsInDirectory(directory, runTest) {
	const fileNames = getFileNamesAndRemoveOutput(directory);
	if (fileNames.includes('_config.js')) {
		loadConfigAndRunTest(directory, runTest);
	} else if (fileNames.length === 0) {
		console.warn(`Removing empty test directory ${directory}`);
		rmSync(directory, {
			force: true,
			recursive: true
		});
	} else {
		describe(basename(directory), () => {
			for (const fileName of fileNames.filter(name => name[0] !== '.').sort()) {
				runTestsInDirectory(join(directory, fileName), runTest);
			}
		});
	}
}

/**
 * @param {string} directory
 */
function getFileNamesAndRemoveOutput(directory) {
	try {
		return readdirSync(directory).filter(fileName => {
			if (fileName === '_actual') {
				rmSync(join(directory, '_actual'), {
					force: true,
					recursive: true
				});
				return false;
			}
			if (fileName === '_actual.js') {
				unlinkSync(join(directory, '_actual.js'));
				return false;
			}
			return true;
		});
	} catch (error) {
		if (error.code === 'ENOTDIR') {
			throw new Error(
				`${directory} is not located next to a "_config.js" file but is not a directory or old test output either. Please inspect and consider removing the file.`
			);
		}
		throw error;
	}
}

exports.getFileNamesAndRemoveOutput = getFileNamesAndRemoveOutput;

/**
 * @template {TestConfigBase} C
 * @param {string} directory
 * @param {(directory: string, config: C) => void} runTest
 */
function loadConfigAndRunTest(directory, runTest) {
	const configFile = join(directory, '_config.js');
	const config = require(configFile);
	if (!config || !config.description) {
		throw new Error(`Found invalid config without description: ${configFile}`);
	}
	if (
		(!config.skipIfWindows || platform !== 'win32') &&
		(!config.onlyWindows || platform === 'win32') &&
		(!config.minNodeVersion || config.minNodeVersion <= Number(/^v(\d+)/.exec(version)[1]))
	) {
    if (!(config.options?.checks?.bundlerTimings ?? config.options?.checks?.pluginTimings)) {
      config.expectedWarnings ??= [];
      config.expectedWarnings.push("PLUGIN_TIMINGS");
    }
		runTest(directory, config);
	}
}

/**
 * @param {string} actualDirectory
 * @param {string} expectedDirectory
 */
exports.assertDirectoriesAreEqual = function assertDirectoriesAreEqual(
	actualDirectory,
	expectedDirectory
) {
	const actualFiles = fixturify.readSync(actualDirectory);

	let expectedFiles;
	try {
		expectedFiles = fixturify.readSync(expectedDirectory);
	} catch {
		expectedFiles = [];
	}
	assertFilesAreEqual(actualFiles, expectedFiles);
};

function assertFilesAreEqual(actualFiles, expectedFiles, directories = []) {
	for (const fileName of Object.keys({ ...actualFiles, ...expectedFiles })) {
		const pathSegments = [...directories, fileName];
		if (typeof actualFiles[fileName] === 'object' && typeof expectedFiles[fileName] === 'object') {
			assertFilesAreEqual(actualFiles[fileName], expectedFiles[fileName], pathSegments);
			continue;
		}

		const shortName = pathSegments.join('/');
		assert.strictEqual(
			`${shortName}: ${actualFiles[fileName]}`,
			`${shortName}: ${expectedFiles[fileName]}`
		);
	}
}

exports.assertFilesAreEqual = assertFilesAreEqual;

/**
 * @param {string} actual
 * @param {string} expected
 */
exports.assertIncludes = function assertIncludes(actual, expected) {
	try {
		assert.ok(
			actual.includes(expected),
			`${JSON.stringify(actual)}\nshould include\n${JSON.stringify(expected)}`
		);
	} catch (error) {
		error.actual = actual;
		error.expected = expected;
		throw error;
	}
};

/**
 * @param {string} actual
 * @param {string} expected
 */
exports.assertDoesNotInclude = function assertDoesNotInclude(actual, expected) {
	try {
		assert.ok(
			!actual.includes(expected),
			`${JSON.stringify(actual)}\nshould not include\n${JSON.stringify(expected)}`
		);
	} catch (error) {
		error.actual = actual;
		error.expected = expected;
		throw error;
	}
};

/**
 * Workaround a race condition in fs.writeFileSync that temporarily creates
 * an empty file for a brief moment which may be read by rollup watch - even
 * if the content being overwritten is identical.
 *
 * @param {string} filePath
 * @param {string} contents
 */
function atomicWriteFileSync(filePath, contents) {
	const stagingPath = filePath + '_';
	writeFileSync(stagingPath, contents);
	renameSync(stagingPath, filePath);
}

exports.atomicWriteFileSync = atomicWriteFileSync;

/**
 * It appears that on macOS, it sometimes takes long for the file system to update
 *
 * @param {string} filePath
 * @param {string} contents
 */
exports.writeAndSync = function writeAndSync(filePath, contents) {
	const file = openSync(filePath, 'w');
	writeSync(file, contents);
	fsyncSync(file);
	closeSync(file);
};

/**
 * Sometimes, watchers on macOS do not seem to fire. In those cases, it helps
 * to write the same content again. This function returns a callback to stop
 * further updates.
 *
 * @param {string} filePath
 * @param {string} contents
 */
exports.writeAndRetry = function writeAndRetry(filePath, contents) {
	let retries = 0;
	let updateRetryTimeout;

	const writeFile = () => {
		if (retries > 0) {
			console.error(`RETRIED writeFile (${retries})`);
		}
		retries++;
		atomicWriteFileSync(filePath, contents);
		updateRetryTimeout = setTimeout(writeFile, 1000);
	};

	writeFile();
	return () => clearTimeout(updateRetryTimeout);
};

/**
 * @param {any} object
 * @param {any} replaced
 */
exports.replaceDirectoryInStringifiedObject = function replaceDirectoryInStringifiedObject(
	object,
	replaced
) {
	return JSON.stringify(object, null, 2).replace(
		new RegExp(
			JSON.stringify(JSON.stringify(replaced).slice(1, -1)).slice(1, -1) + '[/\\\\]*',
			'g'
		),
		'**/'
	);
};

// const acornParser = Parser.extend(importAssertions);

// exports.verifyAstPlugin = {
// 	name: 'verify-ast',
// 	moduleParsed: ({ ast, code }) => {
// 		const acornAst = acornParser.parse(code, { ecmaVersion: 'latest', sourceType: 'module' });
// 		assert.deepStrictEqual(
// 			JSON.parse(JSON.stringify(ast, replaceStringifyValues), reviveStringifyValues),
// 			JSON.parse(JSON.stringify(acornAst, replaceStringifyValues), reviveStringifyValues)
// 		);
// 	}
// };

// const replaceStringifyValues = (key, value) => {
// 	switch (value?.type) {
// 		case 'ImportDeclaration':
// 		case 'ExportNamedDeclaration':
// 		case 'ExportAllDeclaration': {
// 			const { attributes } = value;
// 			if (attributes) {
// 				delete value.attributes;
// 				if (attributes.length > 0) {
// 					value.assertions = attributes;
// 				}
// 			}
// 			break;
// 		}
// 		case 'ImportExpression': {
// 			const { options } = value;
// 			delete value.options;
// 			if (options) {
// 				value.arguments = [options];
// 			}
// 		}
// 	}

// 	return key.startsWith('_')
// 		? undefined
// 		: typeof value == 'bigint'
// 		? `~BigInt${value.toString()}`
// 		: value instanceof RegExp
// 		? `~RegExp${JSON.stringify({ flags: value.flags, source: value.source })}`
// 		: value;
// };

// const reviveStringifyValues = (_, value) =>
// 	typeof value === 'string'
// 		? value.startsWith('~BigInt')
// 			? BigInt(value.slice(7))
// 			: value.startsWith('~RegExp')
// 			? new RegExp(JSON.parse(value.slice(7)).source, JSON.parse(value.slice(7)).flags)
// 			: value
// 		: value;

/**
 * Whether Rolldown emits this log but Rollup does not, so Rollup's tests do not expect it.
 * @param {RollupLog} log
 * @returns {boolean}
 */
exports.isRolldownOnlyLog = function isRolldownOnlyLog(log) {
	return (
		log.code === 'INEFFECTIVE_DYNAMIC_IMPORT' ||
		// Rollup has not deprecated `inlineDynamicImports`.
		(log.code === 'DEPRECATED_FEATURE' &&
			log.message.startsWith('`inlineDynamicImports` option is deprecated'))
	);
};

/**
 * Adapts plugins to exclude \0rolldown/runtime.js and unwrap render errors for Rollup assertions.
 * This is needed because Rolldown exposes the runtime to transform hooks,
 * but Rollup test plugins don't expect this internal module.
 * @param {Plugin | Plugin[] | Promise<Plugin> | undefined | null} plugin
 * @returns {Plugin | Plugin[] | Promise<Plugin> | undefined | null}
 */
function adaptPluginForRolldown(plugin) {
	// Handle null, undefined, and other falsy values
	if (plugin == null) return plugin;

	// Handle promises - wrap the resolved value
	if (plugin instanceof Promise) {
		return plugin.then(adaptPluginForRolldown);
	}

	// Handle arrays (which may be nested)
	if (Array.isArray(plugin)) {
		return plugin.map(adaptPluginForRolldown);
	}

	// Handle non-object values
	if (typeof plugin !== 'object') return plugin;

	const wrapped = { ...plugin };

	if (plugin.transform) {
		const original = plugin.transform;
		// Wrap with Rolldown's filter format - exclude only the rolldown runtime
		wrapped.transform = {
			filter: { id: { exclude: [/^\0rolldown\/runtime/] } },
			handler: typeof original === 'function' ? original : original.handler
		};
	}

	if (plugin.renderError) {
		const original = plugin.renderError;
		wrapped.renderError = {
			...(typeof original === 'function' ? {} : original),
			handler(error) {
				// Rolldown wraps plugin errors and adds their names to the build summary.
				assert.strictEqual(error.errors.length, 1);
				const [originalError] = error.errors;
				const handler = typeof original === 'function' ? original : original.handler;
				return handler.call(this, Object.assign(new Error(), originalError, {
					message: originalError.plugin
						? `[plugin ${originalError.plugin}] ${originalError.message}`
						: originalError.message
				}));
			}
		};
	}

	return wrapped;
}

exports.adaptPluginForRolldown = adaptPluginForRolldown;

// Fake require test runner exports.
require.cache[join(__dirname, '../../../rollup/test/utils.js')] = { exports };
