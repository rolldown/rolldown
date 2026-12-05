use std::{
  path::{Path, PathBuf},
  sync::OnceLock,
};

use crate::{
  integration_test::{IntegrationTest, NamedBundlerOptions},
  test_config::read_test_config,
};
use rolldown::{BundlerOptions, plugin::__inner::SharedPluginable};
use rolldown_common::PreserveEntrySignatures;
use rolldown_testing_config::{ConfigVariant, TestConfig, TestMeta};

pub struct Fixture {
  config_path: PathBuf,
  fixture_path: PathBuf,
}

// Using std once lock to store env variable
static NEEDS_EXTENDED_TESTS: OnceLock<bool> = OnceLock::new();
/// A function to get the API key.
///
/// This is the idiomatic way to wrap the OnceLock, providing a clean,
/// easy-to-use interface.
fn needs_extended_tests() -> bool {
  *NEEDS_EXTENDED_TESTS
    .get_or_init(|| std::env::var("NEEDS_EXTENDED").ok().unwrap_or("true".to_owned()) == "true")
}

impl Fixture {
  pub fn new(path: impl AsRef<Path>) -> Self {
    // Paths could be UNC format in windows, see https://github.com/rust-lang/rust/issues/42869 for more details
    let path = dunce::simplified(path.as_ref());

    Self { fixture_path: path.to_path_buf(), config_path: path.join("_config.json") }
  }

  pub fn run_integration_test(self) {
    run_on_runtime(self.run_inner(vec![]));
  }

  pub fn run_integration_test_with_plugins(self, plugins: Vec<SharedPluginable>) {
    run_on_runtime(self.run_inner(plugins));
  }

  async fn run_inner(self, plugins: Vec<SharedPluginable>) {
    let TestConfig { config: mut options, meta, mut config_variants } =
      read_test_config(&self.config_path);

    if options.cwd.is_none() {
      options.cwd = Some(self.fixture_path.clone());
    }

    if needs_extended_tests() {
      Self::apply_extended_tests(&meta, &options, &mut config_variants);
    }

    let configs = std::iter::once(NamedBundlerOptions {
      options: options.clone(),
      description: None,
      snapshot: None,
      config_name: None,
      expect_execution_failure: meta.expect_execution_failure.clone(),
    })
    .chain(config_variants.into_iter().map(|variant| NamedBundlerOptions {
      options: variant.apply(&options),
      description: Some(variant.description()),
      snapshot: variant.snapshot,
      config_name: variant.config_name,
      expect_execution_failure: variant.expect_execution_failure,
    }))
    .collect::<Vec<_>>();

    IntegrationTest::new(meta, self.fixture_path.clone()).run_multiple(configs, plugins).await;
  }

  fn apply_extended_tests(
    meta: &TestMeta,
    options: &BundlerOptions,
    config_variants: &mut Vec<ConfigVariant>,
  ) {
    use rolldown::determine_minify_internal_exports_default;
    use rolldown_common::RawMinifyOptions;

    if meta.extended_tests.opposite_minify_internal_exports
      && options.minify_internal_exports.is_none()
    {
      // Determine what the default value would be based on format and minify settings
      let default_value = determine_minify_internal_exports_default(
        options.format,
        options.minify.as_ref().unwrap_or(&RawMinifyOptions::Bool(false)),
      );

      // Test the opposite of the default
      let test_value = !default_value;

      config_variants.push(ConfigVariant {
        config_name: Some("extended-minify-internal-exports".to_string()),
        minify_internal_exports: Some(test_value),
        snapshot: Some(false),
        expect_execution_failure: meta.expect_execution_failure.clone(),
        ..Default::default()
      });
    }

    if meta.extended_tests.preserve_entry_signatures_strict
      && options.preserve_entry_signatures.is_none()
    {
      config_variants.push(ConfigVariant {
        config_name: Some("extended-preserve-entry-signatures-strict".to_string()),
        preserve_entry_signatures: Some(PreserveEntrySignatures::Strict),
        snapshot: Some(false),
        expect_execution_failure: meta.expect_execution_failure.clone(),
        ..Default::default()
      });
    }

    if meta.extended_tests.preserve_entry_signatures_allow_extension
      && options.preserve_entry_signatures.is_none()
    {
      config_variants.push(ConfigVariant {
        config_name: Some("extended-preserve-entry-signatures-allow-extension".to_string()),
        preserve_entry_signatures: Some(PreserveEntrySignatures::AllowExtension),
        snapshot: Some(false),
        expect_execution_failure: meta.expect_execution_failure.clone(),
        ..Default::default()
      });
    }
  }
}

/// Polls the test on a runtime worker, as production polls a build, so its Rayon calls run on the
/// runtime's pool and other work can stack on them. Polled on the test thread, they would go to
/// Rayon's global pool instead. See internal-docs/async-runtime/design.md, "Rules for code on the
/// runtime".
fn run_on_runtime(test: impl Future<Output = ()> + Send + 'static) {
  let task = rolldown_utils::futures::spawn(Box::pin(test));
  if let Err(err) = rolldown_utils::futures::block_on(task) {
    panic!("{err}");
  }
}
