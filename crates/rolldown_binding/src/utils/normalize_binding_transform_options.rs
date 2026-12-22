use oxc::transformer::{HelperLoaderMode, HelperLoaderOptions};
use oxc_transform_napi::{HelperMode, TransformOptions};
use rolldown_common::{
  BundlerTransformOptions, CompilerAssumptions, DecoratorOptions, Either,
  IsolatedDeclarationsOptions, JsxOptions, PluginsOptions, ReactRefreshOptions,
  StyledComponentsOptions, TypeScriptOptions,
};

pub fn normalize_binding_transform_options(options: TransformOptions) -> BundlerTransformOptions {
  let TransformOptions {
    assumptions,
    typescript,
    decorator,
    plugins,
    jsx,
    target,
    helpers,
    // Omitted from rolldown's `transform` type or normalized separately.
    lang: _,
    source_type: _,
    cwd: _,
    inject: _,
    define: _,
    sourcemap: _,
  } = options;

  let jsx = jsx.map(|jsx| match jsx {
    napi::Either::A(jsx) => Either::Left(jsx),
    napi::Either::B(oxc_transform_napi::JsxOptions {
      runtime,
      development,
      throw_if_namespace,
      pure,
      import_source,
      pragma,
      pragma_frag,
      refresh,
    }) => {
      let refresh = refresh.map(|refresh| match refresh {
        napi::Either::A(refresh) => Either::Left(refresh),
        napi::Either::B(oxc_transform_napi::ReactRefreshOptions {
          refresh_reg,
          refresh_sig,
          emit_full_signatures,
        }) => Either::Right(ReactRefreshOptions { refresh_reg, refresh_sig, emit_full_signatures }),
      });
      Either::Right(JsxOptions {
        runtime,
        development,
        throw_if_namespace,
        pure,
        import_source,
        pragma,
        pragma_frag,
        refresh,
      })
    }
  });

  let target = target.map(|target| match target {
    napi::Either::A(v) => Either::Left(v),
    napi::Either::B(v) => Either::Right(v),
  });

  let decorator = decorator.map(
    |oxc_transform_napi::DecoratorOptions {
       legacy,
       lower,
       emit_decorator_metadata,
       strict_null_checks,
     }| { DecoratorOptions { legacy, lower, emit_decorator_metadata, strict_null_checks } },
  );

  let typescript = typescript.map(|typescript| {
    let oxc_transform_napi::TypeScriptOptions {
      jsx_pragma,
      jsx_pragma_frag,
      only_remove_type_imports,
      allow_namespaces,
      allow_declare_fields,
      remove_class_fields_without_initializer,
      declaration,
      rewrite_import_extensions,
      // Always enabled.
      optimize_const_enums: _,
      optimize_enums: _,
    } = typescript;
    let declaration = declaration.map(
      |oxc_transform_napi::IsolatedDeclarationsOptions { strip_internal, sourcemap }| {
        IsolatedDeclarationsOptions { strip_internal, sourcemap }
      },
    );
    let rewrite_import_extensions = rewrite_import_extensions.map(|v| match v {
      napi::Either::A(v) => Either::Left(v),
      napi::Either::B(v) => Either::Right(v),
    });

    TypeScriptOptions {
      declaration,
      jsx_pragma,
      jsx_pragma_frag,
      only_remove_type_imports,
      allow_namespaces,
      allow_declare_fields,
      remove_class_fields_without_initializer,
      rewrite_import_extensions,
    }
  });

  let assumptions = assumptions.map(
    |oxc_transform_napi::CompilerAssumptions {
       ignore_function_length,
       no_document_all,
       object_rest_no_symbols,
       pure_getters,
       set_public_class_fields,
     }| CompilerAssumptions {
      ignore_function_length,
      no_document_all,
      object_rest_no_symbols,
      pure_getters,
      set_public_class_fields,
    },
  );

  let plugins = plugins.map(
    |oxc_transform_napi::PluginsOptions {
       styled_components,
       // Always enabled.
       tagged_template_escape: _,
     }| PluginsOptions {
      styled_components: styled_components.map(
        |oxc_transform_napi::StyledComponentsOptions {
           display_name,
           file_name,
           ssr,
           transpile_template_literals,
           minify,
           css_prop,
           pure,
           namespace,
           meaningless_file_names,
           top_level_import_paths,
         }| StyledComponentsOptions {
          display_name,
          file_name,
          ssr,
          transpile_template_literals,
          minify,
          css_prop,
          pure,
          namespace,
          meaningless_file_names,
          top_level_import_paths,
        },
      ),
    },
  );

  let helpers = helpers.map(|oxc_transform_napi::Helpers { mode }| HelperLoaderOptions {
    mode: mode
      .map(|mode| match mode {
        HelperMode::Runtime => HelperLoaderMode::Runtime,
        HelperMode::External => HelperLoaderMode::External,
      })
      .unwrap_or_default(),
    module_name: HelperLoaderOptions::default().module_name,
  });

  BundlerTransformOptions { jsx, target, decorator, typescript, assumptions, plugins, helpers }
}
