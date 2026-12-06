use super::BuildEvent;
use crate::{types::diagnostic_options::DiagnosticOptions, types::event_kind::EventKind};

#[derive(Debug)]
pub enum InvalidOptionType {
  UnsupportedCodeSplittingFormat(String),
  UnsupportedDevModeFormat(String),
  InvalidOutputFile,
  OutputFileWithoutName(String),
  InvalidOutputDirOption,
  NoEntryPoint,
  ManualCodeSplittingWithoutGroups(Vec<String>),
  InvalidContext(String),
  IncludeDependenciesRecursivelyWithConflictPreserveEntrySignatures(String),
  IncludeDependenciesRecursivelyWithImplicitPreserveEntrySignatures,
  OnDemandWrappingWithoutStrictExecutionOrder,
  InvalidFilenamePattern { pattern: String, pattern_name: String },
  InvalidFilenameSubstitution { name: String, pattern_name: String },
  CodeSplittingDisabledWithMultipleInputs,
  CodeSplittingDisabledWithPreserveModules,
  ManglePropertiesWithMultipleChunks,
  UnsupportedMinifyLegalComments,
  HashLengthTooLong { pattern_name: String, received: usize, max: usize },
  HashLengthTooShort { pattern_name: String, received: usize, min: usize, chunk_count: u32 },
  InvalidEmittedFileName(String),
  NulByteInFilename { pattern_name: String },
  InlineCommonChunksInvalidMaxSize(String),
  InlineCommonChunksInvalidMaxDuplicatedSize(String),
  InlineCommonChunksRequirement(&'static str),
}

#[derive(Debug)]
pub struct InvalidOption {
  pub invalid_option_type: InvalidOptionType,
}

impl BuildEvent for InvalidOption {
  fn kind(&self) -> EventKind {
    EventKind::InvalidOptionError
  }

  fn message(&self, _opts: &DiagnosticOptions) -> String {
    match &self.invalid_option_type {
        InvalidOptionType::UnsupportedCodeSplittingFormat(format) => {
          format!("Invalid value \"{format}\" for option \"output.format\" - UMD and IIFE are not supported for code-splitting builds. For single entry builds, you can set `output.codeSplitting` to `false` to disable code-splitting.")
        }
        InvalidOptionType::UnsupportedDevModeFormat(format) => {
          format!("Invalid value \"{format}\" for option \"output.format\" - \"experimental.devMode\" only supports the \"esm\" format. Set \"output.format\" to \"esm\" when using dev mode.")
        }
        InvalidOptionType::InvalidOutputFile => "Invalid value for option \"output.file\" - When building multiple chunks, the \"output.dir\" option must be used, not \"output.file\". You may set `output.codeSplitting` to `false` when using dynamic imports.".to_string(),
        InvalidOptionType::OutputFileWithoutName(file) => {
          format!("Invalid value \"{file}\" for option \"output.file\" - it does not contain a file name. Please provide a path that ends with a file name.")
        }
        InvalidOptionType::InvalidOutputDirOption => "Invalid value for option \"output.dir\" - you must set either \"output.file\" for a single-file build or \"output.dir\" when generating multiple chunks.".to_string(),
        InvalidOptionType::NoEntryPoint =>"You must supply `options.input` to rolldown, you should at least provide one entrypoint via `options.input` or `this.emitFile({type: 'chunk', ...})` (https://rolldown.rs/reference/Interface.PluginContext#in-depth-type-chunk)".to_string(),
        InvalidOptionType::ManualCodeSplittingWithoutGroups(options) => {
          let options_list = options.join(", ");
          format!("Manual code splitting options ({options_list}) specified without groups. These options have no effect without groups - you should either add groups to use manual code splitting or remove these options.")
        }
        InvalidOptionType::InvalidContext(options) => {
            format!("\"{options}\" is an illegitimate identifier for option \"context\". You may use a legitimate context identifier instead.")
        }
        InvalidOptionType::IncludeDependenciesRecursivelyWithConflictPreserveEntrySignatures(value) => {
          let fix = if value == "strict" {
            "- Set `preserveEntrySignatures` either to false or 'allow-extension', or enable `output.strictExecutionOrder`"
          } else {
            "- Set `preserveEntrySignatures` either to false or 'allow-extension'"
          };
          [
            "Invalid option combination detected:",
            "",
            "- codeSplitting.includeDependenciesRecursively = false",
            &format!("- preserveEntrySignatures = \"{value}\""),
            "",
            "To fix:",
            "",
            fix,
          ].join("\n")
        }
        InvalidOptionType::IncludeDependenciesRecursivelyWithImplicitPreserveEntrySignatures => {
          [
            "`preserveEntrySignatures: 'allow-extension'` is set implicitly by Rolldown",
            "",
            "- With `codeSplitting.includeDependenciesRecursively = false`, set `preserveEntrySignatures` to `false` or `'allow-extension'`, or use `'strict'` with `output.strictExecutionOrder` enabled",
            "",
            "To fix:",
            "",
            "- Set `preserveEntrySignatures` either to `false` or 'allow-extension' in your config",
          ].join("\n")
        }
        InvalidOptionType::OnDemandWrappingWithoutStrictExecutionOrder => {
          "`experimental.onDemandWrapping` has no effect because `output.strictExecutionOrder` is disabled. Enable `output.strictExecutionOrder` or remove `experimental.onDemandWrapping`.".to_string()
        }
        InvalidOptionType::InvalidFilenamePattern { pattern, pattern_name } => {
          format!(
            "Invalid pattern \"{pattern}\" for \"{pattern_name}\", patterns can be neither absolute nor relative paths. \
             If you want your files to be stored in a subdirectory, write its name without a leading \
             slash like this: subdirectory/pattern."
          )
        }
        InvalidOptionType::InvalidFilenameSubstitution { name, pattern_name } => {
          format!(
            "Invalid substitution \"{name}\" for placeholder \"[name]\" in \"{pattern_name}\" pattern, \
             can be neither absolute nor relative path."
          )
        }
        InvalidOptionType::CodeSplittingDisabledWithMultipleInputs => {
          "Invalid value \"false\" for option \"output.codeSplitting\" - multiple inputs are not supported when \"output.codeSplitting\" is false.".to_string()
        }
        InvalidOptionType::CodeSplittingDisabledWithPreserveModules => {
          "Invalid value \"false\" for option \"output.codeSplitting\" - this option is not supported for \"output.preserveModules\".".to_string()
        }
        InvalidOptionType::ManglePropertiesWithMultipleChunks => "Invalid value for option \"output.minify.mangleProps\" - property mangling is currently supported only when a build generates one JavaScript chunk. Use a single-chunk build or remove \"mangleProps\".".to_string(),
        InvalidOptionType::UnsupportedMinifyLegalComments => "`output.minify.codegen.legalComments` values 'external' and { linked } do not take effect when minifying yet.".to_string(),
        InvalidOptionType::HashLengthTooLong { pattern_name, received, max } => {
          format!("Hashes cannot be longer than {max} characters, received {received}. Check the \"{pattern_name}\" option.")
        }
        InvalidOptionType::HashLengthTooShort { pattern_name, received, min, chunk_count } => {
          format!("To generate hashes for this number of chunks (currently {chunk_count}), you need a minimum hash size of {min}, received {received}. Check the \"{pattern_name}\" option.")
        }
        InvalidOptionType::InvalidEmittedFileName(name) => {
          format!("The \"fileName\" or \"name\" properties of emitted chunks and assets must be strings that are neither absolute nor relative paths, received \"{name}\".")
        }
        InvalidOptionType::NulByteInFilename { pattern_name } => {
          format!("The \"{pattern_name}\" pattern (or the value returned from the function) would result in a filename with invalid null byte(s) (\\0). This is usually caused by using virtual module IDs (which start with \\0) directly in filenames. Use the module ID without the \\0 prefix, or filter out virtual modules from chunk.moduleIds.")
        }
        InvalidOptionType::InlineCommonChunksInvalidMaxSize(value) => {
          format!("Invalid value {value} for option \"output.codeSplitting.experimentalInlineCommonChunks.maxSize\" - it must be a non-negative safe integer or `Infinity` (`0` disables the feature).")
        }
        InvalidOptionType::InlineCommonChunksInvalidMaxDuplicatedSize(value) => {
          format!("Invalid value {value} for option \"output.codeSplitting.experimentalInlineCommonChunks.maxDuplicatedSize\" - it must be a non-negative safe integer or `Infinity`.")
        }
        InvalidOptionType::InlineCommonChunksRequirement(requirement) => {
          format!("Invalid option combination for \"output.codeSplitting.experimentalInlineCommonChunks\" - a `maxSize` greater than 0 requires {requirement}.")
        }
    }
  }
}
