use derive_more::Debug;
use rustc_hash::{FxBuildHasher, FxHashSet};
use std::{collections::HashSet, sync::Arc};

use napi::bindgen_prelude::{Either, Either4, FnArgs};
use napi_derive::napi;
use oxc_napi::JsRegExp;
use rolldown::{
  CommonjsTreeshakeConfig, CommonjsTreeshakeOption, InnerOptions, ModuleSideEffects,
  ModuleSideEffectsRule,
};
use rolldown_utils::js_regex::HybridRegex;

use crate::types::{
  js_callback::{JsCallbackExt, JsCallbackResultExt},
  js_callback_release::{JsCallbackRelease, UntrackedJsCallback},
};

#[napi]
#[derive(Debug)]
pub enum BindingPropertyReadSideEffects {
  Always,
  True,
  False,
}

#[napi]
#[derive(Debug)]
pub enum BindingPropertyWriteSideEffects {
  Always,
  False,
}

pub type BindingModuleSideEffects = Either4<
  bool,
  HashSet<String, FxBuildHasher>,
  Vec<BindingModuleSideEffectsRule>,
  UntrackedJsCallback<FnArgs<(String, bool)>, Option<bool>>,
>;

#[napi_derive::napi(object, object_to_js = false)]
#[derive(Debug)]
pub struct BindingTreeshake {
  #[napi(
    ts_type = "boolean | ReadonlyArray<string> | BindingModuleSideEffectsRule[] | ((id: string, external: boolean) => boolean | undefined)"
  )]
  #[debug("ModuleSideEffects(...)")]
  pub module_side_effects: BindingModuleSideEffects,
  pub annotations: Option<bool>,
  #[napi(ts_type = "ReadonlyArray<string>")]
  pub manual_pure_functions: Option<FxHashSet<String>>,
  pub unknown_global_side_effects: Option<bool>,
  pub invalid_import_side_effects: Option<bool>,
  pub commonjs: Option<Either<bool, BindingTreeshakeCommonjs>>,
  pub property_read_side_effects: Option<BindingPropertyReadSideEffects>,
  pub property_write_side_effects: Option<BindingPropertyWriteSideEffects>,
  pub try_catch_deoptimization: Option<bool>,
}

#[napi_derive::napi(object, object_to_js = false)]
#[derive(Debug, Default)]
pub struct BindingTreeshakeCommonjs {
  pub require_usage: Option<bool>,
}

#[napi_derive::napi(object, object_to_js = false)]
#[derive(Debug, Default)]
pub struct BindingModuleSideEffectsRule {
  #[napi(ts_type = "RegExp | undefined")]
  pub test: Option<JsRegExp>,
  pub side_effects: bool,
  pub external: Option<bool>,
}

impl BindingTreeshake {
  /// The close of the owner of the options releases the `moduleSideEffects` function through
  /// `callbacks`.
  pub fn into_treeshake_options(
    self,
    callbacks: &JsCallbackRelease,
  ) -> anyhow::Result<rolldown::TreeshakeOptions> {
    let value = self;
    let module_side_effects = match value.module_side_effects {
      Either4::A(value) => ModuleSideEffects::Boolean(value),
      Either4::B(rules) => ModuleSideEffects::IdSet(rules),
      Either4::C(rules) => {
        let mut ret = Vec::with_capacity(rules.len());
        for rule in rules {
          if rule.test.is_none() && rule.external.is_none() {
            anyhow::bail!(
              "Each rule in `treeshake.moduleSideEffects` must set `test` or `external`."
            );
          }
          let test = match rule.test {
            Some(test) => Some(HybridRegex::with_flags(&test.source, &test.flags)?),
            None => None,
          };
          ret.push(ModuleSideEffectsRule {
            test,
            side_effects: rule.side_effects,
            external: rule.external,
          });
        }
        ModuleSideEffects::Rules(ret)
      }
      Either4::D(ts_fn) => {
        let ts_fn = callbacks.track(ts_fn);
        ModuleSideEffects::Function(Arc::new(move |id: &str, is_external: bool| {
          let id = id.to_string();
          let ts_fn = ts_fn.clone();
          Box::pin(async move {
            ts_fn
              .invoke_async((id.clone(), is_external).into())
              .await
              .context("treeshake.moduleSideEffects option")
              .map_err(anyhow::Error::from)
          })
        }))
      }
    };

    let property_read_side_effects = value.property_read_side_effects.map(|v| match v {
      BindingPropertyReadSideEffects::Always => rolldown::PropertyReadSideEffects::Always,
      BindingPropertyReadSideEffects::True => rolldown::PropertyReadSideEffects::True,
      BindingPropertyReadSideEffects::False => rolldown::PropertyReadSideEffects::False,
    });

    let property_write_side_effects = value.property_write_side_effects.map(|v| match v {
      BindingPropertyWriteSideEffects::Always => rolldown::PropertyWriteSideEffects::Always,
      BindingPropertyWriteSideEffects::False => rolldown::PropertyWriteSideEffects::False,
    });

    Ok(rolldown::TreeshakeOptions::Option(InnerOptions {
      module_side_effects,
      annotations: value.annotations,
      manual_pure_functions: value.manual_pure_functions,
      unknown_global_side_effects: value.unknown_global_side_effects,
      invalid_import_side_effects: value.invalid_import_side_effects,
      commonjs: value.commonjs.map(|commonjs| match commonjs {
        Either::A(enabled) => CommonjsTreeshakeOption::Bool(enabled),
        Either::B(config) => CommonjsTreeshakeOption::Config(CommonjsTreeshakeConfig {
          require_usage: config.require_usage,
        }),
      }),
      property_read_side_effects,
      property_write_side_effects,
      try_catch_deoptimization: value.try_catch_deoptimization,
    }))
  }
}
