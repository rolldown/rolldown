use itertools::Either;
use oxc_resolver::TsConfig;
use rolldown_error::BuildDiagnostic;

use crate::{JsxOptions, bundler_options::BundlerTransformOptions};

/// Merge transform options with tsconfig compiler options.
///
/// - `transform_options`: The base transform options to merge into
/// - `tsconfig`: The tsconfig to read compiler options from
/// - `warn_on_conflict`: If true, add warnings to the returned Vec when options conflict
pub fn merge_transform_options_with_tsconfig(
  mut transform_options: BundlerTransformOptions,
  tsconfig: &TsConfig,
  warn_on_conflict: bool,
) -> (BundlerTransformOptions, Vec<BuildDiagnostic>) {
  let mut warnings = Vec::new();
  let compiler_options = &tsconfig.compiler_options;

  // when both the normal options and tsconfig is set, we want to prioritize the normal options
  if compiler_options.jsx.as_deref() == Some("preserve") {
    if transform_options
      .jsx
      .as_ref()
      .is_none_or(|jsx| matches!(jsx, Either::Right(right) if right.runtime.is_none()))
    {
      transform_options.jsx = Some(Either::Left(String::from("preserve")));
    } else if warn_on_conflict {
      warnings.push(
        BuildDiagnostic::configuration_field_conflict(
          "transform",
          "jsx",
          "tsconfig.json",
          "compilerOptions.jsx",
        )
        .with_severity_warning(),
      );
    }
  }

  if !matches!(&transform_options.jsx, Some(Either::Left(left)) if left == "preserve") {
    let mut jsx = if let Some(Either::Right(jsx)) = transform_options.jsx {
      jsx
    } else {
      JsxOptions::default()
    };

    if compiler_options.jsx_factory.is_some() {
      if jsx.pragma.is_none() {
        jsx.pragma.clone_from(&compiler_options.jsx_factory);
      } else if warn_on_conflict {
        warnings.push(
          BuildDiagnostic::configuration_field_conflict(
            "transform.jsx",
            "pragma",
            "tsconfig.json",
            "compilerOptions.jsxFactory",
          )
          .with_severity_warning(),
        );
      }
    }
    if compiler_options.jsx_import_source.is_some() {
      if jsx.import_source.is_none() {
        jsx.import_source.clone_from(&compiler_options.jsx_import_source);
      } else if warn_on_conflict {
        warnings.push(
          BuildDiagnostic::configuration_field_conflict(
            "transform.jsx",
            "importSource",
            "tsconfig.json",
            "compilerOptions.jsxImportSource",
          )
          .with_severity_warning(),
        );
      }
    }
    if compiler_options.jsx_fragment_factory.is_some() {
      if jsx.pragma_frag.is_none() {
        jsx.pragma_frag.clone_from(&compiler_options.jsx_fragment_factory);
      } else if warn_on_conflict {
        warnings.push(
          BuildDiagnostic::configuration_field_conflict(
            "transform.jsx",
            "pragmaFrag",
            "tsconfig.json",
            "compilerOptions.jsxFragmentFactory",
          )
          .with_severity_warning(),
        );
      }
    }

    if jsx.runtime.is_none() {
      match compiler_options.jsx.as_deref() {
        Some("react") => {
          jsx.runtime = Some(String::from("classic"));
          // this option should not be set when using classic runtime
          jsx.import_source = None;
        }
        Some("react-jsx") => {
          jsx.runtime = Some(String::from("automatic"));
          // these options should not be set when using automatic runtime
          jsx.pragma = None;
          jsx.pragma_frag = None;
        }
        Some("react-jsxdev") => jsx.development = Some(true),
        _ => {}
      }
    }

    transform_options.jsx = Some(Either::Right(jsx));
  }

  if transform_options.decorator.as_ref().is_none_or(|decorator| decorator.legacy.is_none()) {
    let mut decorator = transform_options.decorator.unwrap_or_default();

    if compiler_options.experimental_decorators.is_some() {
      decorator.legacy = compiler_options.experimental_decorators;
      if decorator.legacy == Some(true) {
        // `lower` only applies to standard decorators, and Oxc warns when both are set.
        decorator.lower = None;
      }
    }

    if compiler_options.emit_decorator_metadata.is_some() {
      decorator.emit_decorator_metadata = compiler_options.emit_decorator_metadata;
    }

    transform_options.decorator = Some(decorator);
  } else if warn_on_conflict {
    if compiler_options.experimental_decorators.is_some() {
      warnings.push(
        BuildDiagnostic::configuration_field_conflict(
          "transform.decorator",
          "legacy",
          "tsconfig.json",
          "compilerOptions.experimentalDecorators",
        )
        .with_severity_warning(),
      );
    }
    if compiler_options.emit_decorator_metadata.is_some()
      && transform_options.decorator.as_ref().is_some_and(|d| d.emit_decorator_metadata.is_some())
    {
      warnings.push(
        BuildDiagnostic::configuration_field_conflict(
          "transform.decorator",
          "emitDecoratorMetadata",
          "tsconfig.json",
          "compilerOptions.emitDecoratorMetadata",
        )
        .with_severity_warning(),
      );
    }
  }

  // `strictNullChecks` (falling back to `strict`, mirroring tsc's `strictNullChecks ?? strict`)
  // controls whether `null`/`undefined` are elided from union `design:type` metadata. It only
  // has an effect when decorator metadata is emitted, so only forward it then. Otherwise we
  // would attach it to a `decorator` option for every TS project that sets `strict`/
  // `strictNullChecks` (i.e. almost all of them) without using decorators.
  //
  // The explicit `transform.decorator.strictNullChecks` option wins over tsconfig. When
  // tsconfig sets neither flag we keep the transformer default (`true`), aligning with
  // TypeScript 6.0+, where `strict` (and thus `strictNullChecks`) is enabled by default.
  if let Some(decorator) =
    transform_options.decorator.as_mut().filter(|d| d.emit_decorator_metadata == Some(true))
  {
    if decorator.strict_null_checks.is_none() {
      decorator.strict_null_checks =
        compiler_options.strict_null_checks.or(compiler_options.strict);
    } else if warn_on_conflict
      && (compiler_options.strict_null_checks.is_some() || compiler_options.strict.is_some())
    {
      warnings.push(
        BuildDiagnostic::configuration_field_conflict(
          "transform.decorator",
          "strictNullChecks",
          "tsconfig.json",
          "compilerOptions.strictNullChecks",
        )
        .with_severity_warning(),
      );
    }
  }

  // | preserveValueImports | importsNotUsedAsValues | verbatimModuleSyntax | onlyRemoveTypeImports |
  // | -------------------- | ---------------------- | -------------------- |---------------------- |
  // | false                | remove                 | false                | false                 |
  // | false                | preserve, error        | -                    | -                     |
  // | true                 | remove                 | -                    | -                     |
  // | true                 | preserve, error        | true                 | true                  |
  let mut typescript = transform_options.typescript.unwrap_or_default();
  if typescript.only_remove_type_imports.is_none() {
    if compiler_options.verbatim_module_syntax.is_some() {
      typescript.only_remove_type_imports = compiler_options.verbatim_module_syntax;
    } else if compiler_options.preserve_value_imports.is_some()
      || compiler_options.imports_not_used_as_values.is_some()
    {
      let preserve_value_imports = compiler_options.preserve_value_imports.unwrap_or(false);
      let imports_not_used_as_values =
        compiler_options.imports_not_used_as_values.as_deref().unwrap_or("remove");
      typescript.only_remove_type_imports = if !preserve_value_imports
        && imports_not_used_as_values == "remove"
      {
        Some(true)
      } else if preserve_value_imports
        && (imports_not_used_as_values == "preserve" || imports_not_used_as_values == "error")
      {
        Some(false)
      } else {
        warnings.push(
            BuildDiagnostic::unsupported_tsconfig_option(format!(
              "preserveValueImports={preserve_value_imports} + importsNotUsedAsValues={imports_not_used_as_values} in tsconfig.json is not supported. Please migrate to the verbatimModuleSyntax option."
            ))
            .with_severity_warning(),
          );
        Some(false)
      };
    }
  } else if warn_on_conflict && compiler_options.verbatim_module_syntax.is_some() {
    warnings.push(
      BuildDiagnostic::configuration_field_conflict(
        "transform.typescript",
        "onlyRemoveTypeImports",
        "tsconfig.json",
        "compilerOptions.verbatimModuleSyntax",
      )
      .with_severity_warning(),
    );
  }

  let disable_use_define_for_class_fields = !compiler_options
    .use_define_for_class_fields
    .unwrap_or_else(|| is_use_define_for_class_fields(compiler_options.target.as_deref()));

  let mut assumptions = transform_options.assumptions.unwrap_or_default();
  assumptions.set_public_class_fields = Some(disable_use_define_for_class_fields);
  typescript.remove_class_fields_without_initializer = Some(disable_use_define_for_class_fields);

  transform_options.typescript = Some(typescript);
  transform_options.assumptions = Some(assumptions);

  (transform_options, warnings)
}

/// Check if ES target implies useDefineForClassFields should be true
fn is_use_define_for_class_fields(target: Option<&str>) -> bool {
  let Some(target) = target else { return false };

  if target.len() < 3 || !&target[..2].eq_ignore_ascii_case("es") {
    return false;
  }

  let reset = &target[2..];
  if reset.eq_ignore_ascii_case("next") {
    return true;
  }

  reset.parse::<usize>().is_ok_and(|x| x > 2021)
}
