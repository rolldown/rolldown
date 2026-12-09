//! Naming convention:
//! - All kinds that will terminate the build process should be named with a postfix "Error".
use std::fmt::Display;

#[derive(Debug, Clone, Copy)]
pub enum EventKind {
  // --- These kinds are copied from rollup: https://github.com/rollup/rollup/blob/0b665c31833525c923c0fc20f43ebfca748c6670/src/utils/logs.ts#L102-L179
  AmbiguousExternalNamespaceError = 0,
  /// Whether to emit warnings when detecting circular dependency.
  ///
  /// Circular dependencies lead to a bigger bundle size and sometimes cause execution order issues and are better to avoid.
  ///
  /// {@include ../docs/checks-circular-dependency.md}
  CircularDependency = 1,
  CircularReexportError = 2,
  /// Whether to emit warnings when detecting uses of direct `eval`s.
  ///
  /// See [Avoiding Direct `eval` in Troubleshooting page](https://rolldown.rs/guide/troubleshooting#avoiding-direct-eval) for more details.
  Eval = 3,
  IllegalIdentifierAsNameError = 4,
  InvalidExportOptionError = 5,
  InvalidOptionError = 6,
  InvalidTlaFormatError = 7,
  MissingExportError = 8,
  /// Whether to emit warnings when the `output.globals` option is missing when needed.
  ///
  /// See [`output.globals`](https://rolldown.rs/reference/OutputOptions.globals).
  MissingGlobalName = 9,
  /// Whether to emit warnings when the `output.name` option is missing when needed.
  ///
  /// See [`output.name`](https://rolldown.rs/reference/OutputOptions.name).
  MissingNameOptionForIifeExport = 10,
  /// Whether to emit warnings when a `#__PURE__` / `@__PURE__` annotation has no effect due to its position.
  ///
  /// Annotations placed where they cannot annotate a call expression (e.g. before a non-call expression,
  /// before a statement declaration, or between an identifier and `=` in a variable declarator) are
  /// ignored by the parser. Matches Rollup's `INVALID_ANNOTATION` log code.
  ///
  /// By default, warnings are emitted only for local project files inside `cwd` and outside
  /// `node_modules`. Set this option to `false` to disable the warning entirely.
  ///
  /// @since 1.0.2
  InvalidAnnotation = 11,
  /// Whether to emit warnings when the way to export values is ambiguous.
  ///
  /// See [`output.exports`](https://rolldown.rs/reference/OutputOptions.exports).
  MixedExports = 12,
  ParseError = 13,
  /// Whether to emit warnings when an entrypoint cannot be resolved.
  UnresolvedEntry = 14,
  /// Whether to emit warnings when an import cannot be resolved.
  UnresolvedImport = 15,
  /// Whether to emit warnings when files generated have the same name with different contents.
  ///
  /// {@include ../docs/checks-filename-conflict.md}
  FilenameConflict = 16,
  FilenameOutsideOutputDirectoryError = 17,
  FileNotFoundError = 18,
  /// Whether to emit warnings for module-level directives other than `use strict`.
  ///
  /// @since 1.2.9
  ModuleLevelDirective = 45,
  InvalidExternalIdError = 52,
  ExternalModulesCannotBeTransformedToModulesError = 53,
  // !! Only add new kind if it's not covered by the kinds from rollup !!

  // --- These kinds are derived from esbuild
  AssignToImportError = 19,
  /// Whether to emit warnings when a CommonJS variable is used in an ES module.
  ///
  /// CommonJS variables like `module` and `exports` are treated as global variables in ES modules and may not work as expected.
  ///
  /// {@include ../docs/checks-commonjs-variable-in-esm.md}
  CommonJsVariableInEsm = 20,
  /// Whether to emit warnings when an imported variable is not exported.
  ///
  /// If the code is importing a variable that is not exported by the imported module, the value will always be `undefined`. This might be a mistake in the code.
  ///
  /// {@include ../docs/checks-import-is-undefined.md}
  ImportIsUndefined = 21,
  UnsupportedFeatureError = 22,
  /// Whether to emit warnings when `import.meta` is not supported with the output format and is replaced with an empty object (`{}`).
  ///
  /// See [`import.meta` in Non-ESM Output Formats page](https://rolldown.rs/in-depth/non-esm-output-formats#import-meta) for more details.
  EmptyImportMeta = 23,

  // --- These kinds are rolldown specific
  JsonParseError = 24,
  IllegalReassignmentError = 25,
  InvalidDefineConfigError = 26,
  ResolveError = 27,
  UnhandleableError = 28,
  UnloadableDependencyError = 29,
  TransformError = 30,
  ToleratedTransform = 31,

  NapiError = 32,
  /// Whether to emit warnings when a namespace is called as a function.
  ///
  /// A module namespace object is an object and not a function. Calling it as a function will cause a runtime error.
  ///
  /// {@include ../docs/checks-cannot-call-namespace.md}
  CannotCallNamespace = 33,
  /// Whether to emit warnings when a config value is overridden by another config value with a higher priority.
  ///
  /// {@include ../docs/checks-configuration-field-conflict.md}
  ConfigurationFieldConflict = 34,
  /// Whether to emit warnings when a plugin that is covered by a built-in feature is used.
  ///
  /// Using built-in features is generally more performant than using plugins.
  PreferBuiltinFeature = 35,
  BundlerInitializeError = 36,
  PluginError = 37,
  AlreadyClosedError = 38,
  /// Whether to emit warnings when Rolldown could not clean the output directory.
  ///
  /// See [`output.cleanDir`](https://rolldown.rs/reference/OutputOptions.cleanDir).
  CouldNotCleanDirectory = 39,
  /// Whether to emit warnings when plugins and option callbacks take significant time during the build process.
  ///
  /// {@include ../docs/checks-plugin-timings.md}
  ///
  /// @since 1.2.10
  PluginTimings = 40,
  /// Whether to emit warnings when both the code and postBanner contain shebang
  ///
  /// Having multiple shebangs in a file is a syntax error.
  DuplicateShebang = 41,
  TsConfigError = 42,
  /// Whether to emit warnings when a tsconfig option or combination of options is not supported.
  UnsupportedTsconfigOption = 43,
  RuntimeModuleSymbolNotFoundError = 44,
  /// Whether to emit warnings when a module is dynamically imported but also statically imported, making the dynamic import ineffective for code splitting.
  IneffectiveDynamicImport = 46,
  RequireTlaError = 47,
  /// Whether to emit info logs when a barrel module has a very large number of re-exports (more than 5000).
  ///
  /// Such modules can significantly slow down module resolution. Consider using
  /// [`@rolldown/plugin-transform-imports`](https://github.com/rolldown/plugins/tree/main/packages/transform-imports)
  /// to rewrite barrel imports at the source level so the barrel file is never loaded.
  ///
  /// See [Large barrel modules](https://rolldown.rs/in-depth/lazy-barrel-optimization#large-barrel-modules) for more details.
  ///
  /// @since 1.0.1
  LargeBarrelModules = 48,
  /// Whether to emit warnings when a plugin transforms code without generating a sourcemap.
  ///
  /// @since 1.1.0
  SourcemapBroken = 49,
  /// Whether to emit warnings when multiple star re-exports provide the same name from different modules.
  ///
  /// @since 1.2.5
  NamespaceConflict = 50,
  /// Whether to emit warnings when a missing export is replaced with an undefined binding.
  ///
  /// @since 1.2.14
  ShimmedExport = 51,
  /// Whether to emit warnings when an import uses the legacy `assert` keyword instead of `with`.
  ///
  /// @since 1.3.0
  DeprecatedImportAssertion = 54,
  /// Whether to emit warnings when the options of a dynamic import are not statically analyzable while `experimental.importAttributes` is on.
  ///
  /// @since 1.3.0
  InvalidImportAttribute = 55,
  /// Whether to emit warnings when the import attributes of an external module are dropped because the output format is not ESM.
  ///
  /// See [Import attributes in Non-ESM Output Formats page](https://rolldown.rs/in-depth/non-esm-output-formats#import-attributes) for more details.
  ///
  /// @since 1.3.4
  DroppedImportAttribute = 57,
  LazyBarrelUnloadedBindingError = 56,
  /// Whether to emit warnings when `experimental.chunkOptimization.avoidRedundantChunkLoads` cannot fold modules into the chunks that already load them, because the chunk graph it plans on has an import cycle before any fold.
  ///
  /// The cycle is usually closed by a re-export that nothing uses: a module loaded as an entry keeps every re-export, so it still counts as an import of the module it re-exports from. Removing the re-export, or dynamically importing the module that declares the value instead of the re-exporting one, breaks the cycle.
  ///
  /// {@include ../docs/checks-ineffective-chunk-optimization.md}
  ///
  /// @since unreleased
  IneffectiveChunkOptimization = 58,
  NonExternalSourcePhaseImportError = 59,
  SourcePhaseFormatUnsupportedError = 60,
}

impl Display for EventKind {
  fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
    match self {
      // --- Copied from rollup
      EventKind::AmbiguousExternalNamespaceError => write!(f, "AMBIGUOUS_EXTERNAL_NAMESPACES"),
      EventKind::NamespaceConflict => write!(f, "NAMESPACE_CONFLICT"),
      EventKind::ShimmedExport => write!(f, "SHIMMED_EXPORT"),
      EventKind::DeprecatedImportAssertion => write!(f, "DEPRECATED_IMPORT_ASSERTION"),
      EventKind::InvalidImportAttribute => write!(f, "INVALID_IMPORT_ATTRIBUTE"),
      EventKind::DroppedImportAttribute => write!(f, "DROPPED_IMPORT_ATTRIBUTE"),
      EventKind::LazyBarrelUnloadedBindingError => write!(f, "LAZY_BARREL_UNLOADED_BINDING"),
      EventKind::IneffectiveChunkOptimization => write!(f, "INEFFECTIVE_CHUNK_OPTIMIZATION"),
      EventKind::CircularDependency => write!(f, "CIRCULAR_DEPENDENCY"),
      EventKind::CircularReexportError => write!(f, "CIRCULAR_REEXPORT"),
      EventKind::Eval => write!(f, "EVAL"),
      EventKind::IllegalIdentifierAsNameError => write!(f, "ILLEGAL_IDENTIFIER_AS_NAME"),
      EventKind::InvalidExportOptionError => write!(f, "INVALID_EXPORT_OPTION"),
      EventKind::InvalidOptionError => write!(f, "INVALID_OPTION"),
      EventKind::InvalidTlaFormatError => write!(f, "INVALID_TLA_FORMAT"),
      EventKind::MixedExports => write!(f, "MIXED_EXPORTS"),
      EventKind::MissingGlobalName => write!(f, "MISSING_GLOBAL_NAME"),
      EventKind::MissingNameOptionForIifeExport => write!(f, "MISSING_NAME_OPTION_FOR_IIFE_EXPORT"),
      EventKind::InvalidAnnotation => write!(f, "INVALID_ANNOTATION"),
      EventKind::MissingExportError => write!(f, "MISSING_EXPORT"),
      EventKind::ParseError => write!(f, "PARSE_ERROR"),
      EventKind::UnresolvedEntry => write!(f, "UNRESOLVED_ENTRY"),
      EventKind::UnresolvedImport => write!(f, "UNRESOLVED_IMPORT"),
      EventKind::FilenameConflict => write!(f, "FILE_NAME_CONFLICT"),
      EventKind::FilenameOutsideOutputDirectoryError => {
        write!(f, "FILE_NAME_OUTSIDE_OUTPUT_DIRECTORY")
      }
      EventKind::FileNotFoundError => write!(f, "FILE_NOT_FOUND"),
      EventKind::ModuleLevelDirective => write!(f, "MODULE_LEVEL_DIRECTIVE"),
      EventKind::InvalidExternalIdError => write!(f, "INVALID_EXTERNAL_ID"),
      EventKind::ExternalModulesCannotBeTransformedToModulesError => {
        write!(f, "EXTERNAL_MODULES_CANNOT_BE_TRANSFORMED_TO_MODULES")
      }
      EventKind::NonExternalSourcePhaseImportError => write!(f, "NON_EXTERNAL_SOURCE_PHASE_IMPORT"),
      EventKind::SourcePhaseFormatUnsupportedError => write!(f, "SOURCE_PHASE_FORMAT_UNSUPPORTED"),

      // --- Derived from esbuild
      EventKind::AssignToImportError => write!(f, "ASSIGN_TO_IMPORT"),
      EventKind::CommonJsVariableInEsm => write!(f, "COMMONJS_VARIABLE_IN_ESM"),
      EventKind::ImportIsUndefined => write!(f, "IMPORT_IS_UNDEFINED"),
      EventKind::UnsupportedFeatureError => write!(f, "UNSUPPORTED_FEATURE"),
      EventKind::EmptyImportMeta => write!(f, "EMPTY_IMPORT_META"),

      // --- Rolldown specific
      EventKind::JsonParseError => write!(f, "JSON_PARSE"),
      EventKind::IllegalReassignmentError => write!(f, "ILLEGAL_REASSIGNMENT"),
      EventKind::InvalidDefineConfigError => write!(f, "INVALID_DEFINE_CONFIG"),
      EventKind::ResolveError => write!(f, "RESOLVE_ERROR"),
      EventKind::UnhandleableError => write!(f, "UNHANDLEABLE_ERROR"),
      EventKind::UnloadableDependencyError => write!(f, "UNLOADABLE_DEPENDENCY"),
      EventKind::TransformError => write!(f, "TRANSFORM_ERROR"),
      EventKind::ToleratedTransform => write!(f, "TOLERATED_TRANSFORM"),

      EventKind::NapiError => write!(f, "NAPI_ERROR"),
      EventKind::CannotCallNamespace => write!(f, "CANNOT_CALL_NAMESPACE"),
      EventKind::ConfigurationFieldConflict => write!(f, "CONFIGURATION_FIELD_CONFLICT"),
      EventKind::PreferBuiltinFeature => write!(f, "PREFER_BUILTIN_FEATURE"),
      EventKind::BundlerInitializeError => write!(f, "BUNDLER_INITIALIZE_ERROR"),
      EventKind::PluginError => write!(f, "PLUGIN_ERROR"),
      EventKind::AlreadyClosedError => write!(f, "ALREADY_CLOSED"),
      EventKind::CouldNotCleanDirectory => write!(f, "COULD_NOT_CLEAN_DIRECTORY"),
      EventKind::PluginTimings => write!(f, "PLUGIN_TIMINGS"),
      EventKind::DuplicateShebang => write!(f, "DUPLICATE_SHEBANG"),
      EventKind::TsConfigError => write!(f, "TSCONFIG_ERROR"),
      EventKind::UnsupportedTsconfigOption => write!(f, "UNSUPPORTED_TSCONFIG_OPTION"),
      EventKind::RuntimeModuleSymbolNotFoundError => {
        write!(f, "RUNTIME_MODULE_SYMBOL_NOT_FOUND")
      }
      EventKind::IneffectiveDynamicImport => write!(f, "INEFFECTIVE_DYNAMIC_IMPORT"),
      EventKind::RequireTlaError => write!(f, "REQUIRE_TLA"),
      EventKind::LargeBarrelModules => write!(f, "LARGE_BARREL_MODULES"),
      EventKind::SourcemapBroken => write!(f, "SOURCEMAP_BROKEN"),
    }
  }
}
