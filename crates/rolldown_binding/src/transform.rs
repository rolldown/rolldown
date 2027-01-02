use std::{
  path::{Path, PathBuf},
  sync::Arc,
};

use napi::{Task, bindgen_prelude::AsyncTask};
use napi_derive::napi;
use oxc_resolver::Resolver;
use oxc_resolver_napi::ResolverFactory;
use rolldown::EnhancedTransformResult;
use rolldown_common::{
  EnhancedTransformOptions, TsconfigOption, enhanced_transform as core_enhanced_transform,
};
use rolldown_error::BuildDiagnostic;

use crate::options::binding_transform_options::{
  BindingEnhancedTransformOptions, BindingEnhancedTransformResult,
};

fn resolve_tsconfig_from_resolver(
  options: &mut EnhancedTransformOptions,
  resolver: Option<&Resolver>,
  filename: &str,
) -> Result<(), BuildDiagnostic> {
  let Some(resolver) = resolver else {
    return Ok(());
  };
  if matches!(options.tsconfig, Some(TsconfigOption::Config(_) | TsconfigOption::Disabled)) {
    return Ok(());
  }

  // Pass the resolver's answer through so the core transform does not repeat the lookup.
  options.tsconfig = Some(match resolver.find_tsconfig(Path::new(filename)) {
    Ok(Some(tsconfig)) => TsconfigOption::Config(tsconfig),
    Ok(None) => TsconfigOption::Disabled,
    Err(err) => return Err(BuildDiagnostic::tsconfig_error(err)),
  });
  Ok(())
}

fn enhanced_transform_internal(
  filename: &str,
  source_text: &str,
  options: Option<BindingEnhancedTransformOptions>,
  resolver: Option<&Resolver>,
  yarn_pnp: bool,
) -> napi::Result<BindingEnhancedTransformResult> {
  let options = options.unwrap_or_default();
  let cwd = match options.cwd.as_deref() {
    Some(cwd) => PathBuf::from(cwd),
    None => std::env::current_dir()
      .map_err(|err| napi::Error::from_reason(format!("Failed to get current dir: {err}")))?,
  };
  let mut transform_options = options.into_enhanced_transform_options(filename)?;
  if let Err(err) = resolve_tsconfig_from_resolver(&mut transform_options, resolver, filename) {
    return Ok(BindingEnhancedTransformResult::from_enhanced_transform_result(
      EnhancedTransformResult::new_for_error(vec![err], vec![], vec![]),
      cwd,
    ));
  }

  let result = core_enhanced_transform(filename, source_text, transform_options, yarn_pnp);
  Ok(BindingEnhancedTransformResult::from_enhanced_transform_result(result, cwd))
}

pub struct EnhancedTransformTask {
  filename: String,
  source_text: String,
  options: Option<BindingEnhancedTransformOptions>,
  resolver: Option<Arc<Resolver>>,
  yarn_pnp: bool,
}

#[napi]
impl Task for EnhancedTransformTask {
  type JsValue = BindingEnhancedTransformResult;
  type Output = BindingEnhancedTransformResult;

  fn compute(&mut self) -> napi::Result<Self::Output> {
    enhanced_transform_internal(
      &self.filename,
      &self.source_text,
      self.options.take(),
      self.resolver.as_deref(),
      self.yarn_pnp,
    )
  }

  fn resolve(&mut self, _env: napi::Env, output: Self::Output) -> napi::Result<Self::JsValue> {
    Ok(output)
  }
}

#[napi]
pub fn enhanced_transform(
  filename: String,
  source_text: String,
  options: Option<BindingEnhancedTransformOptions>,
  resolver: Option<&ResolverFactory>,
  yarn_pnp: bool,
) -> AsyncTask<EnhancedTransformTask> {
  // The task runs on another thread and may outlive the JS resolver.
  AsyncTask::new(EnhancedTransformTask {
    filename,
    source_text,
    options,
    resolver: resolver.map(ResolverFactory::resolver),
    yarn_pnp,
  })
}

#[napi]
pub fn enhanced_transform_sync(
  filename: String,
  source_text: String,
  options: Option<BindingEnhancedTransformOptions>,
  resolver: Option<&ResolverFactory>,
  yarn_pnp: bool,
) -> napi::Result<BindingEnhancedTransformResult> {
  let resolver = resolver.map(ResolverFactory::resolver);
  enhanced_transform_internal(&filename, &source_text, options, resolver.as_deref(), yarn_pnp)
}
