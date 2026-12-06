use std::{
  fs,
  io::{Read, Write},
  path::{Path, PathBuf},
  process::Command,
  sync::Arc,
};

use anyhow::Context;
use oxc::parser::{ParseOptions, Parser};
use oxc::span::SourceType;
use rolldown::{
  BundleOutput, Bundler, BundlerBuilder, BundlerOptions, ChecksOptions, IsExternal,
  NormalizedBundlerOptions, OutputFormat, Platform, SourceMapType,
  plugin::{__inner::SharedPluginable, Plugin},
};
use rolldown_common::Output;
use rolldown_dev::{BundlerConfig, DevEngine, DevOptions, DevWatchOptions};
use rolldown_error::BuildResult;
use rolldown_testing_config::{ExpectedExecutionFailure, TestMeta};
use serde_json::{Map, Value};
use sugar_path::SugarPath;

use crate::hidden_module_markers::HiddenModuleMarkersPlugin;
use crate::hmr_files::{
  apply_hmr_edit_files_to_hmr_temp_dir, collect_hmr_edit_files,
  copy_non_hmr_edit_files_to_hmr_temp_dir, get_changed_files_from_hmr_edit_files,
};
use crate::types::{
  BuildArtifactsSnapshot, BuildRoundOutput, DevArtifactsSnapshot, DevRoundOutput, HmrStepOutput,
};

/// RFC 3986 unreserved set — matches the former `urlencoding::encode`: percent-encode
/// everything except `A-Za-z0-9` and `-._~`.
const DATA_URL_ENCODE_SET: &percent_encoding::AsciiSet =
  &percent_encoding::NON_ALPHANUMERIC.remove(b'-').remove(b'.').remove(b'_').remove(b'~');

#[derive(Default)]
pub struct IntegrationTest {
  test_meta: TestMeta,
  // Absolute path of the test folder. It may or may not contain the `_config.json` file.
  test_folder_path: PathBuf,
}

pub struct NamedBundlerOptions {
  /// To show the purpose of this config. Will be `None` for the base config.
  pub description: Option<String>,
  pub options: BundlerOptions,
  // Whether to include the output in the snapshot for this config variant. If not specified, `TestMeta.snapshot` will be used.
  pub snapshot: Option<bool>,
  // Will be injected into `globalThis.__configName`. If not specified, `TestMeta.config_name` will be used.
  pub config_name: Option<String>,
  /// The generated output must fail when executed. A successful execution is an XPASS.
  pub expect_execution_failure: Option<ExpectedExecutionFailure>,
}

fn default_test_input_item() -> rolldown::InputItem {
  rolldown::InputItem { name: Some("main".to_string()), import: "./main.js".to_string() }
}

fn read_output_files(dir: &Path) -> Vec<(PathBuf, Vec<u8>)> {
  let mut files = vec![];
  let mut dirs = vec![dir.to_path_buf()];
  while let Some(dir) = dirs.pop() {
    let Ok(entries) = fs::read_dir(&dir) else { continue };
    for entry in entries {
      let path = entry.unwrap().path();
      if path.is_dir() {
        dirs.push(path);
      } else {
        let content = fs::read(&path).unwrap();
        files.push((path, content));
      }
    }
  }
  files
}

fn restore_output_files(dir: &Path, files: &[(PathBuf, Vec<u8>)]) {
  fs::remove_dir_all(dir)
    .or_else(|err| if err.kind() == std::io::ErrorKind::NotFound { Ok(()) } else { Err(err) })
    .unwrap();
  fs::create_dir_all(dir).unwrap();
  for (path, content) in files {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, content).unwrap();
  }
}

impl IntegrationTest {
  pub fn new(test_meta: TestMeta, test_folder_path: PathBuf) -> Self {
    Self { test_meta, test_folder_path }
  }

  pub async fn bundle(&self, mut options: BundlerOptions) -> BuildResult<BundleOutput> {
    self.apply_test_defaults(&mut options);

    let bundler = Bundler::new(options)?;

    if self.test_meta.write_to_disk && bundler.options().out_dir.as_path().is_dir() {
      std::fs::remove_dir_all(&bundler.options().out_dir)
        .context(bundler.options().out_dir.clone())
        .expect("Failed to clean the output directory");
    }
    build_on_runtime(bundler, self.test_meta.write_to_disk).await.1
  }

  pub async fn run(&self, options: BundlerOptions) {
    self.run_with_plugins(options, vec![]).await;
  }

  pub async fn run_with_plugins(&self, options: BundlerOptions, plugins: Vec<SharedPluginable>) {
    self
      .run_multiple(
        vec![NamedBundlerOptions {
          options,
          description: None,
          snapshot: None,
          config_name: None,
          expect_execution_failure: self.test_meta.expect_execution_failure.clone(),
        }],
        plugins,
      )
      .await;
  }

  /// Determine if output should be executed based on test meta
  fn should_execute_output(&self) -> bool {
    self.test_meta.expect_executed && !self.test_meta.expect_error && self.test_meta.write_to_disk
  }

  /// Validate that all output JS chunks have no syntax errors using oxc parser.
  /// This is especially useful for tests with `expectExecuted: false` where we can't
  /// run the output but still want to ensure it's syntactically valid.
  ///
  /// Skips validation when:
  /// - JSX is preserved (output contains JSX syntax, not valid JS)
  fn validate_output_chunks_syntax(
    bundle_output: &BundleOutput,
    options: &NormalizedBundlerOptions,
  ) {
    // Skip validation if JSX is preserved (output contains JSX syntax)
    if options.transform_options.is_jsx_preserve() {
      return;
    }

    let source_type = match options.format {
      OutputFormat::Cjs => SourceType::cjs(),
      OutputFormat::Esm | OutputFormat::Iife | OutputFormat::Umd => SourceType::mjs(),
    };

    for output in &bundle_output.assets {
      if let Output::Chunk(chunk) = output {
        let allocator = oxc::allocator::Allocator::default();
        let ret = Parser::new(&allocator, &chunk.code, source_type.with_jsx(true))
          .with_options(ParseOptions { allow_return_outside_function: true, ..Default::default() })
          .parse();

        if ret.fatal_error || !ret.diagnostics.is_empty() {
          let errors_str = ret
            .diagnostics
            .iter()
            .map(|e| e.clone().with_source_code(chunk.code.clone()).to_string())
            .collect::<Vec<_>>()
            .join("\n");

          panic!("Syntax error in output chunk '{}':\n{errors_str}", chunk.filename);
        }
      }
    }
  }

  /// Run multiple bundler configurations in HMR mode
  #[expect(clippy::too_many_lines)]
  async fn run_multiple_for_dev(
    &self,
    multiple_options: Vec<NamedBundlerOptions>,
    plugins: Vec<SharedPluginable>,
    hmr_steps: &[Vec<PathBuf>],
  ) -> DevArtifactsSnapshot {
    let test_folder_path = &self.test_folder_path;
    let hmr_temp_dir_path = test_folder_path.join("hmr-temp");
    let mut artifacts_snapshot = DevArtifactsSnapshot::default();

    for mut named_options in multiple_options {
      // Type aliases for nested callback tracking
      type HmrUpdatesBySteps = Arc<
        std::sync::Mutex<
          Vec<Vec<BuildResult<(Vec<rolldown_common::ClientHmrUpdate>, Vec<String>)>>>,
        >,
      >;
      type BuildResultsBySteps = Arc<std::sync::Mutex<Vec<Vec<BuildResult<BundleOutput>>>>>;

      let mut build_snapshot = DevRoundOutput {
        overwritten_test_meta_snapshot: named_options.snapshot.unwrap_or(self.test_meta.snapshot),
        ..Default::default()
      };

      // Setup HMR temp directory
      fs::remove_dir_all(&hmr_temp_dir_path)
        .or_else(|err| if err.kind() == std::io::ErrorKind::NotFound { Ok(()) } else { Err(err) })
        .unwrap();
      copy_non_hmr_edit_files_to_hmr_temp_dir(test_folder_path, &hmr_temp_dir_path);

      named_options.options.cwd = Some(hmr_temp_dir_path.clone());

      let output_dir = format!(
        "{}/{}",
        named_options.options.cwd.as_ref().map_or(".", |cwd| cwd.to_str().unwrap()),
        named_options.options.dir.as_ref().map_or("dist", |v| v)
      );

      let debug_title = named_options.description.clone().unwrap_or_else(String::new);
      if !debug_title.is_empty() {
        build_snapshot.debug_title = Some(debug_title.clone());
      }

      // Create BundlerConfig and DevEngine
      let cwd = named_options.options.cwd.clone().unwrap_or_else(|| self.test_folder_path.clone());

      let bundler_config = BundlerConfig::new(named_options.options.clone(), plugins.clone());

      // Use nested vecs to track which step each callback belongs to
      let hmr_updates_by_steps: HmrUpdatesBySteps = Arc::new(std::sync::Mutex::new(vec![]));
      let build_results_by_steps: BuildResultsBySteps = Arc::new(std::sync::Mutex::new(vec![]));

      let dev_engine = match DevEngine::new(
        bundler_config,
        DevOptions {
          on_hmr_updates: {
            let hmr_updates_by_steps = Arc::clone(&hmr_updates_by_steps);
            Some(Arc::new(move |result| {
              hmr_updates_by_steps
                .lock()
                .unwrap()
                .last_mut()
                .expect("Expected a vec to collect HMR outputs for current step")
                .push(result);
            }))
          },
          on_output: {
            let build_results_by_steps = Arc::clone(&build_results_by_steps);
            Some(Arc::new(move |bundle_result| {
              build_results_by_steps
                .lock()
                .unwrap()
                .last_mut()
                .expect("Expected a vec to collect build outputs for current step")
                .push(bundle_result);
            }))
          },
          watch: Some(DevWatchOptions {
            enabled: Some(false),
            skip_write: !self.test_meta.write_to_disk,
            ..Default::default()
          }),
          ..Default::default()
        },
      ) {
        Ok(engine) => {
          build_snapshot.cwd = Some(engine.bundler_options().await.cwd.clone());
          engine
        }
        Err(errs) => {
          // Set cwd and error, then skip this build round
          build_snapshot.cwd = Some(cwd);
          build_snapshot.initial_output = Some(Err(errs));
          artifacts_snapshot.builds.push(build_snapshot);
          continue;
        }
      };

      // Run initial build (step 0)
      build_results_by_steps.lock().unwrap().push(vec![]);
      dev_engine.run().await.unwrap();
      dev_engine.create_client_for_testing().await;

      // Later builds overwrite the output directory, but a client keeps running the output it
      // loaded until it reloads. Keep the files the test client loaded.
      let mut client_output = read_output_files(Path::new(&output_dir));
      // The last step that reloaded the test client: a full reload, or a full build from
      // `full_build_after_steps`, whose build succeeded. The client then runs the output of that
      // reload and only the patches of later steps.
      let mut reloaded_after_step = None;

      // Process HMR steps
      for (step, hmr_edit_files) in hmr_steps.iter().enumerate() {
        // Prepare new vecs for this step's callbacks
        hmr_updates_by_steps.lock().unwrap().push(vec![]);
        build_results_by_steps.lock().unwrap().push(vec![]);

        apply_hmr_edit_files_to_hmr_temp_dir(test_folder_path, &hmr_temp_dir_path, hmr_edit_files);
        let changed_files = get_changed_files_from_hmr_edit_files(
          test_folder_path,
          &hmr_temp_dir_path,
          hmr_edit_files,
        );
        let watched_files = dev_engine.get_watched_files().await.unwrap();
        assert!(
          changed_files.iter().all(|(file, _)| std::path::Path::new(file)
            .ancestors()
            .any(|path| path.to_str().is_some_and(|path| watched_files.contains(path)))),
          "All changed files must be in watched files: {changed_files:#?} not in {watched_files:#?}"
        );
        dev_engine
          .ensure_task_with_changed_files(
            changed_files.into_iter().map(|(p, e)| (p.into(), e)).collect(),
          )
          .await;

        // Optionally wait for async builds to complete
        if self.test_meta.dev.ensure_latest_build_output_for_each_step {
          dev_engine.ensure_latest_bundle_output().await.unwrap();
        }

        // Like Vite, ignore an update with no changed files.
        let full_reload = hmr_updates_by_steps.lock().unwrap().last().is_some_and(|updates| {
          updates
            .iter()
            .flatten()
            .filter(|(_, changed_files)| !changed_files.is_empty())
            .flat_map(|(updates, _)| updates)
            .any(|u| u.update.is_full_reload())
        });
        let full_build = self.test_meta.dev.full_build_after_steps.contains(&step);
        if full_build {
          dev_engine.trigger_full_build().unwrap();
        }
        if full_reload || full_build {
          dev_engine.ensure_latest_bundle_output().await.unwrap();
          // Like Vite, reload only after a successful build. A failed build drops the reload,
          // and the client keeps the output and patches it already had.
          let build_succeeded = build_results_by_steps
            .lock()
            .unwrap()
            .last()
            .and_then(|results| results.last())
            .is_some_and(Result::is_ok);
          if build_succeeded {
            dev_engine.create_client_for_testing().await;
            client_output = read_output_files(Path::new(&output_dir));
            reloaded_after_step = Some(step);
          }
        }

        // Compare the incremental scan state with a fresh full build of the
        // current file state. Running it per step catches divergences that a
        // later rescan of the affected module would repair. Skipped when the
        // current state does not build (e.g. a step introducing a syntax
        // error), and when this step's incremental build failed: a failed
        // scan is reverted, so the state intentionally stays at the last
        // good build and cannot mirror the current files yet.
        if self.test_meta.dev.check_state_parity {
          let step_failed = {
            let hmr_updates = hmr_updates_by_steps.lock().unwrap();
            let build_results = build_results_by_steps.lock().unwrap();
            hmr_updates.last().is_some_and(|step| step.iter().any(Result::is_err))
              || build_results.last().is_some_and(|step| step.iter().any(Result::is_err))
          };
          if !step_failed {
            let fresh_bundler = BundlerBuilder::default()
              .with_options(named_options.options.clone())
              .with_plugins(plugins.clone())
              .build()
              .expect("failed to build the state parity bundler");
            let (fresh_bundler, fresh_output) = build_on_runtime(fresh_bundler, false).await;
            if fresh_output.is_ok() {
              let incremental_bundler = dev_engine.bundler();
              let incremental_bundler = incremental_bundler.lock().await;
              incremental_bundler.assert_scan_state_parity_with(&fresh_bundler);
            }
          }
        }
      }

      // Collect results
      let mut build_results_by_steps = std::mem::take(&mut *build_results_by_steps.lock().unwrap());
      let hmr_updates_by_steps = std::mem::take(&mut *hmr_updates_by_steps.lock().unwrap());

      // Extract initial build output (first build_results vec)
      let initial_build_results = build_results_by_steps.remove(0);
      let initial_build_output =
        initial_build_results.into_iter().next().expect("Expected initial build output");

      // Transform nested vecs into HmrStepOutput
      let hmr_steps_output: Vec<HmrStepOutput> = hmr_updates_by_steps
        .into_iter()
        .zip(build_results_by_steps)
        .map(|(hmr_updates_vec, build_outputs_vec)| {
          // A step may have 0 or 1 HMR update callbacks
          // (e.g., initial builds don't generate HMR updates)
          let hmr_updates =
            hmr_updates_vec.into_iter().next().unwrap_or_else(|| Ok((vec![], vec![])));

          HmrStepOutput { hmr_updates, build_outputs: build_outputs_vec }
        })
        .collect();

      // Always assign HMR steps (regardless of initial build success/failure)
      build_snapshot.hmr_steps = hmr_steps_output;

      // Verify result and process HMR if successful
      match &initial_build_output {
        Ok(output) => {
          assert!(
            !self.test_meta.expect_error,
            "Expected the bundling to be failed with diagnosable errors, but got success"
          );
          if let Some(expect_warning) = self.test_meta.expect_warning {
            if expect_warning {
              assert!(
                !output.warnings.is_empty(),
                "Expected the bundling to produce warnings, but got none"
              );
            } else {
              assert!(
                output.warnings.is_empty(),
                "Expected the bundling to produce no warnings, but got: {:#?}",
                output.warnings
              );
            }
          }

          if self.test_meta.write_to_disk {
            restore_output_files(Path::new(&output_dir), &client_output);
          }

          // Process HMR updates and patches for execution
          let mut patch_chunks: Vec<(String, Vec<String>)> = vec![];
          for (step, step_output) in build_snapshot.hmr_steps.iter().enumerate() {
            if reloaded_after_step.is_some_and(|reloaded| step <= reloaded) {
              continue;
            }
            if let Ok((client_updates, _changed_files)) = &step_output.hmr_updates {
              for hmr_update in client_updates {
                match &hmr_update.update {
                  rolldown_common::HmrUpdate::Patch(patch) => {
                    let output_path = format!("{}/{}", output_dir, patch.filename);
                    fs::write(&output_path, &patch.code).unwrap();
                    patch_chunks.push((format!("./{}", patch.filename), patch.changed_ids.clone()));
                  }
                  // A full reload that ran reloads the test client, which skips this step. One
                  // left here was dropped, as Vite drops it: its build failed, or it had no
                  // changed files.
                  rolldown_common::HmrUpdate::FullReload { .. }
                  | rolldown_common::HmrUpdate::Noop => {}
                }
              }
            }
          }

          // Execute output if needed
          let bundler_options = dev_engine.bundler_options().await;
          let config_name = named_options
            .config_name
            .as_deref()
            .map(Some)
            .unwrap_or(self.test_meta.config_name.as_deref());
          if self.should_execute_output() {
            Self::execute_output_assets(
              &bundler_options,
              &debug_title,
              &patch_chunks,
              config_name,
              true,
              named_options.expect_execution_failure.as_ref(),
            );
          } else {
            if self.test_meta.write_to_disk {
              Self::execute_output_assets(
                &bundler_options,
                &debug_title,
                &patch_chunks,
                config_name,
                false,
                named_options.expect_execution_failure.as_ref(),
              );
            }
            if !self.test_meta.skip_syntax_validation {
              // When not executing output, validate that all JS chunks are syntactically valid
              Self::validate_output_chunks_syntax(output, &bundler_options);
            }
          }
        }
        Err(errs) => {
          assert!(
            self.test_meta.expect_error,
            "Expected the bundling to be success, but got diagnosable errors: {errs:#?}"
          );
        }
      }

      build_snapshot.initial_output = Some(initial_build_output);
      artifacts_snapshot.builds.push(build_snapshot);
      // Explicitly close the dev engine to shut down the background coordinator task.
      // Without this, the coordinator task would persist across tests under the shared runtime.
      if let Err(err) = dev_engine.close().await {
        panic!(
          "Failed to close dev_engine for integration test in `{}` (title: `{debug_title}`): {err:#?}",
          test_folder_path.display()
        );
      }
    }

    artifacts_snapshot
  }

  /// Run multiple bundler configurations in normal (non-HMR) mode
  async fn run_multiple_for_build(
    &self,
    multiple_options: Vec<NamedBundlerOptions>,
    plugins: Vec<SharedPluginable>,
  ) -> BuildArtifactsSnapshot {
    let mut artifacts_snapshot = BuildArtifactsSnapshot::default();

    for named_options in multiple_options {
      let mut build_snapshot = BuildRoundOutput {
        overwritten_test_meta_snapshot: named_options.snapshot.unwrap_or(self.test_meta.snapshot),
        ..Default::default()
      };

      let debug_title = named_options.description.clone().unwrap_or_else(String::new);
      if !debug_title.is_empty() {
        build_snapshot.debug_title = Some(debug_title.clone());
      }

      // Try to create bundler
      let cwd = named_options.options.cwd.clone().unwrap_or_else(|| self.test_folder_path.clone());

      let bundler_result = Bundler::with_plugins(named_options.options, plugins.clone());

      let bundler = match bundler_result {
        Ok(bundler) => {
          build_snapshot.cwd = Some(bundler.options().cwd.clone());
          bundler
        }
        Err(errs) => {
          assert!(
            named_options.expect_execution_failure.is_none(),
            "Expected the bundler to be success, but failed to create it: {errs:#?}"
          );
          // Set cwd and error, then skip this build round
          build_snapshot.cwd = Some(cwd);
          build_snapshot.initial_output = Some(Err(errs));
          artifacts_snapshot.builds.push(build_snapshot);
          continue;
        }
      };

      let cwd = bundler.options().cwd.clone();
      if self.test_meta.write_to_disk {
        let abs_output_dir = cwd.join(&bundler.options().out_dir);
        if abs_output_dir.is_dir() {
          std::fs::remove_dir_all(&abs_output_dir)
            .context(format!("{}", abs_output_dir.display()))
            .expect("Failed to clean the output directory");
        }
      }
      let (bundler, bundle_output) = build_on_runtime(bundler, self.test_meta.write_to_disk).await;

      // Verify result and execute output if needed
      match &bundle_output {
        Ok(output) => {
          assert!(
            !self.test_meta.expect_error,
            "Expected the bundling to be failed with diagnosable errors, but got success"
          );
          if let Some(expect_warning) = self.test_meta.expect_warning {
            if expect_warning {
              assert!(
                !output.warnings.is_empty(),
                "Expected the bundling to produce warnings, but got none"
              );
            } else {
              assert!(
                output.warnings.is_empty(),
                "Expected the bundling to produce no warnings, but got: {:#?}",
                output.warnings
              );
            }
          }
          let config_name = named_options
            .config_name
            .as_deref()
            .map(Some)
            .unwrap_or(self.test_meta.config_name.as_deref());
          if self.should_execute_output() {
            Self::execute_output_assets(
              bundler.options(),
              &debug_title,
              &[],
              config_name,
              true,
              named_options.expect_execution_failure.as_ref(),
            );
          } else {
            if self.test_meta.write_to_disk {
              Self::execute_output_assets(
                bundler.options(),
                &debug_title,
                &[],
                config_name,
                false,
                named_options.expect_execution_failure.as_ref(),
              );
            }
            if !self.test_meta.skip_syntax_validation {
              // When not executing output, validate that all JS chunks are syntactically valid
              Self::validate_output_chunks_syntax(output, bundler.options());
            }
          }
        }
        Err(errs) => {
          assert!(
            self.test_meta.expect_error,
            "Expected the bundling to be success, but got diagnosable errors: {errs:#?}"
          );
        }
      }

      build_snapshot.initial_output = Some(bundle_output);
      artifacts_snapshot.builds.push(build_snapshot);
    }

    artifacts_snapshot
  }

  /// Dispatcher that routes to HMR or normal build based on presence of HMR edit files
  pub async fn run_multiple(
    &self,
    mut multiple_options: Vec<NamedBundlerOptions>,
    mut plugins: Vec<SharedPluginable>,
  ) {
    // Registered last so it runs right before the internal minify pass; see the module docs of
    // `hidden_module_markers` for why snapshots need it.
    plugins.push(Plugin::new_shared(HiddenModuleMarkersPlugin {
      hide_runtime_module: self.test_meta.hidden_runtime_module,
    }));

    let test_folder_path = &self.test_folder_path;

    // Detect HMR mode by checking for HMR edit files
    let hmr_temp_dir_path = test_folder_path.join("hmr-temp");
    let hmr_steps = collect_hmr_edit_files(test_folder_path, &hmr_temp_dir_path);
    let hmr_mode_enabled = !hmr_steps.is_empty();

    for expected_failure in
      multiple_options.iter().filter_map(|options| options.expect_execution_failure.as_ref())
    {
      assert!(
        !expected_failure.reason.trim().is_empty(),
        "`expectExecutionFailure.reason` must not be empty or whitespace-only",
      );
      assert!(
        !expected_failure.output_contains.is_empty(),
        "`expectExecutionFailure.outputContains` must contain at least one matcher",
      );
      assert!(
        expected_failure.output_contains.iter().all(|matcher| !matcher.trim().is_empty()),
        "`expectExecutionFailure.outputContains` entries must not be empty or whitespace-only",
      );
    }

    assert!(
      !hmr_mode_enabled
        || multiple_options.iter().all(|options| options.expect_execution_failure.is_none()),
      "`expectExecutionFailure` is not supported by HMR fixtures",
    );
    assert!(
      !self.test_meta.expect_error
        || multiple_options.iter().all(|options| options.expect_execution_failure.is_none()),
      "`expectExecutionFailure` cannot be combined with `expectError`",
    );
    assert!(
      self.test_meta.write_to_disk
        || multiple_options.iter().all(|options| options.expect_execution_failure.is_none()),
      "`expectExecutionFailure` requires `writeToDisk: true`",
    );

    // Apply test defaults to all options
    for named_options in &mut multiple_options {
      self.apply_test_defaults(&mut named_options.options);
    }

    // Dispatch to appropriate build method and generate snapshot
    let snapshot_content = if hmr_mode_enabled {
      let artifacts_snapshot =
        Box::pin(self.run_multiple_for_dev(multiple_options, plugins, &hmr_steps)).await;
      artifacts_snapshot.render(&self.test_meta)
    } else {
      let artifacts_snapshot =
        Box::pin(self.run_multiple_for_build(multiple_options, plugins)).await;
      artifacts_snapshot.render(&self.test_meta)
    };

    // Generate snapshot
    self.snapshot_bundle_output(test_folder_path, &snapshot_content);
  }

  fn apply_test_defaults(&self, options: &mut BundlerOptions) {
    if options.cwd.is_none() {
      options.cwd = Some(self.test_folder_path.clone());
    }

    if options.external.is_none() {
      options.external =
        Some(IsExternal::from(vec!["node:assert".to_string(), "node:assert/strict".to_string()]));
    }

    if options.input.is_none() {
      options.input = Some(vec![default_test_input_item()]);
    }

    let output_ext = "js";

    if options.entry_filenames.is_none() {
      if self.test_meta.hash_in_filename {
        options.entry_filenames = Some(format!("[name]-[hash].{output_ext}").into());
      } else {
        options.entry_filenames = Some(format!("[name].{output_ext}").into());
      }
    }

    if options.chunk_filenames.is_none() {
      if self.test_meta.hash_in_filename {
        options.chunk_filenames = Some(format!("[name]-[hash].{output_ext}").into());
      } else {
        options.chunk_filenames = Some(format!("[name].{output_ext}").into());
      }
    }

    if self.test_meta.visualize_sourcemap {
      if options.sourcemap.is_none() {
        options.sourcemap = Some(SourceMapType::File);
      } else if !matches!(options.sourcemap, Some(SourceMapType::File)) {
        panic!("`visualizeSourcemap` is only supported with `sourcemap: 'file'`")
      }
    }
    if options.sourcemap.is_none() && self.test_meta.visualize_sourcemap {
      options.sourcemap = Some(SourceMapType::File);
    }

    if let Some(experimental) = &mut options.experimental {
      if let Some(dev_mode) = &mut experimental.dev_mode {
        if dev_mode.implement.is_none() {
          dev_mode.implement = Some(format!(
            "{}\n{}",
            include_str!("../../rolldown_plugin_hmr/src/runtime/runtime-extra-dev-common.js"),
            include_str!("./hmr-runtime.js")
          ));
        }
      }
    }

    // The test harness disables bundler timings by default to reduce snapshot noise.
    if let Some(checks) = &mut options.checks {
      checks.bundler_timings.get_or_insert(checks.plugin_timings.unwrap_or(false));
    } else {
      options.checks = Some(ChecksOptions { bundler_timings: Some(false), ..Default::default() });
    }
  }

  fn snapshot_bundle_output(&self, path: &Path, content: &str) {
    // Configure insta to use the fixture path as the snapshot path
    if self.test_meta.snapshot {
      let mut settings = insta::Settings::clone_current();
      settings.set_snapshot_path(path);
      settings.set_prepend_module_to_snapshot(false);
      settings.remove_input_file();
      settings.set_omit_expression(true);
      settings.bind(|| {
        insta::assert_snapshot!("artifacts", content);
      });
    }
  }

  fn execute_output_assets(
    options: &NormalizedBundlerOptions,
    test_title: &str,
    patch_chunks: &[(String, Vec<String>)],
    config_name: Option<&str>,
    execute_compiled_entries: bool,
    expected_execution_failure: Option<&ExpectedExecutionFailure>,
  ) {
    let cwd = options.cwd.clone();
    let dist_folder = cwd.join(&options.out_dir);

    let is_expect_executed_under_esm = matches!(options.format, OutputFormat::Esm)
      || (!matches!(options.format, OutputFormat::Cjs)
        && matches!(options.platform, Platform::Browser));

    // add a dummy `package.json` to allow `import and export` when output module format is `esm`
    if is_expect_executed_under_esm {
      let package_json_path = dist_folder.join("package.json");
      let mut package_json = std::fs::File::options()
        .create(true)
        .write(true)
        .truncate(true)
        .read(true)
        .open(package_json_path)
        .unwrap();
      let mut json_string = String::new();
      package_json.read_to_string(&mut json_string).unwrap();
      let mut json: Value =
        serde_json::from_str(&json_string).unwrap_or(Value::Object(Map::default()));
      json["type"] = "module".into();
      package_json.write_all(serde_json::to_string_pretty(&json).unwrap().as_bytes()).unwrap();
    }

    let test_script =
      if cwd.join("_test.cjs").exists() { cwd.join("_test.cjs") } else { cwd.join("_test.mjs") };

    let mut node_command = Command::new("node");

    let globals_injection =
      Self::generate_globals_injection_for_execute_output(config_name, patch_chunks, options);

    if !globals_injection.is_empty() {
      let inject_script_url = format!(
        "data:text/javascript,{}",
        percent_encoding::utf8_percent_encode(&globals_injection, DATA_URL_ENCODE_SET)
      );
      node_command.arg("--import");
      node_command.arg(inject_script_url);
    }

    if test_script.exists() {
      node_command.arg(test_script);
    } else if !execute_compiled_entries {
      assert!(
        expected_execution_failure.is_none(),
        "`expectExecutionFailure` requires a `_test.mjs`/`_test.cjs` script or executable entries",
      );
      return;
    } else {
      // make sure to set this: https://github.com/nodejs/node/issues/59374
      node_command.arg("--input-type=module");

      let mut compiled_entries = options
        .input
        .iter()
        .map(|item| {
          let name = item.name.clone().expect("inputs must have `name` in `_config.json`");
          let ext = "js";
          format!("{name}.{ext}")
        })
        .map(|name| dist_folder.join(name))
        .map(|path| {
          if cfg!(target_os = "windows") {
            // Only URLs with a scheme in: file, data, and node are supported by the default ESM loader. On Windows, absolute paths must be valid file:// URLs.
            format!("file://{}", path.to_str().expect("should be valid utf8").replace('\\', "/"))
          } else {
            path.to_str().expect("should be valid utf8").to_string()
          }
        })
        .collect::<Vec<_>>();

      let post_globals_injection =
        Self::generate_post_globals_injection_for_execute_output(patch_chunks, &dist_folder);
      if !post_globals_injection.is_empty() {
        let inject_script_url = format!(
          "data:text/javascript,{}",
          percent_encoding::utf8_percent_encode(&post_globals_injection, DATA_URL_ENCODE_SET)
        );
        compiled_entries.push(inject_script_url);
      }

      node_command.arg("--eval");
      node_command.arg(
        compiled_entries
          .into_iter()
          .map(|s| format!("import '{s}';"))
          .collect::<Vec<_>>()
          .join("\n"),
      );
    }

    let output = node_command.output().unwrap();

    if output.status.success() {
      if let Some(expected_failure) = expected_execution_failure {
        panic!(
          "XPASS: generated output was expected to fail execution: {}",
          expected_failure.reason
        );
      }
      return;
    }

    #[expect(clippy::print_stdout)]
    {
      let stdout_utf8 = std::str::from_utf8(&output.stdout).unwrap();
      let stderr_utf8 = std::str::from_utf8(&output.stderr).unwrap();

      if let Some(expected_failure) = expected_execution_failure
        && output.status.code().is_some()
      {
        assert!(
          !expected_failure.output_contains.is_empty(),
          "`expectExecutionFailure.outputContains` must contain at least one matcher",
        );
        let process_output = format!("{stdout_utf8}\n{stderr_utf8}");
        for expected in &expected_failure.output_contains {
          assert!(
            process_output.contains(expected),
            "execution failed for a different reason than expected ({reason}); missing {expected:?}\nstdout:\n{stdout_utf8}\nstderr:\n{stderr_utf8}",
            reason = expected_failure.reason,
          );
        }
        return;
      }

      println!(
        "⬇️⬇️ Failed to execute command {test_title} ⬇️⬇️\n{node_command:?}\n⬆️⬆️ end  ⬆️⬆️"
      );
      panic!(
        "⬇️⬇️ stderr {test_title} ⬇️⬇️\n{stderr_utf8}\n⬇️⬇️ stdout ⬇️⬇️\n{stdout_utf8}\n⬆️⬆️ end  ⬆️⬆️",
      );
    }
  }

  fn generate_globals_injection_for_execute_output(
    config_name: Option<&str>,
    patch_chunks: &[(String, Vec<String>)],
    _options: &NormalizedBundlerOptions,
  ) -> String {
    let mut stmts = vec![];

    if let Some(config_name) = config_name {
      stmts.push(format!("globalThis.__configName = `{config_name}`;"));
    }

    if !patch_chunks.is_empty() {
      // Each entry carries the patch file plus the push envelope's changedIds — the
      // test runtime's walk driver consumes them the way the real client consumes the
      // `{changedIds, url, seq}` envelope.
      let patch_chunks_array = patch_chunks
        .iter()
        .map(|(file, changed_ids)| {
          serde_json::json!({ "file": file, "changedIds": changed_ids }).to_string()
        })
        .collect::<Vec<_>>()
        .join(",");
      stmts.push(format!("globalThis.__testPatches = [{patch_chunks_array}];"));
    }

    stmts.join("\n")
  }

  fn generate_post_globals_injection_for_execute_output(
    patch_chunks: &[(String, Vec<String>)],
    dist_folder: &Path,
  ) -> String {
    if patch_chunks.is_empty() {
      return String::new();
    }

    format!(
      "\
import url from 'node:url';
import path from 'node:path';

const dir = '{}';
setTimeout(async () => {{
  for (const patchChunk of globalThis.__testPatches) {{
    const file = path.join(dir, patchChunk.file);
    try {{
      await import(url.pathToFileURL(file));
      globalThis.__rolldown_runtime__.__testApplyHmr(patchChunk.changedIds);
    }} catch (error) {{
      console.error('Error executing a patch:', error);
      process.exitCode = 1;
      break;
    }}
  }}
}}, 0);
      ",
      dist_folder.to_str().unwrap().replace('\\', "\\\\") // escape backslashes in Windows paths
    )
  }
}

/// Runs a build on a runtime worker, as production does, so its Rayon calls run on the runtime's
/// pool and other work can stack on them. The checks stay on the test thread, where the test
/// harness captures their output. See internal-docs/async-runtime/design.md, "Rules for code on
/// the runtime".
pub async fn build_on_runtime(
  mut bundler: Bundler,
  write: bool,
) -> (Bundler, BuildResult<BundleOutput>) {
  report_worker_panics_on_stderr();
  rolldown_utils::futures::spawn(Box::pin(async move {
    let output = if write { bundler.write().await } else { bundler.generate().await };
    (bundler, output)
  }))
  .await
  .unwrap_or_else(|err| panic!("the build panicked: {err} (where: see stderr)"))
}

/// libtest captures a thread's output into the test that spawned it, and the first test spawns the
/// runtime workers (and they spawn the reader and helper threads), so a later build's panic report
/// would be lost and its `JoinError` keeps only the message. Write panics on those threads to the
/// real stderr, which libtest does not capture. libtest names every test thread after its test.
fn report_worker_panics_on_stderr() {
  static INSTALL: std::sync::Once = std::sync::Once::new();
  INSTALL.call_once(|| {
    let previous = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
      let thread = std::thread::current();
      let name = thread.name();
      if name
        .is_none_or(|name| name.starts_with("napi-async-runtime") || name.starts_with("rolldown-"))
      {
        use std::io::Write as _;
        let backtrace = if std::env::var_os("RUST_BACKTRACE").is_some_and(|value| value != "0") {
          std::backtrace::Backtrace::force_capture()
        } else {
          std::backtrace::Backtrace::capture()
        };
        let mut stderr = std::io::stderr().lock();
        let _ = writeln!(stderr, "thread '{}' {info}", name.unwrap_or("<unnamed>"));
        if backtrace.status() == std::backtrace::BacktraceStatus::Captured {
          let _ = writeln!(stderr, "{backtrace}");
        }
      }
      previous(info);
    }));
  });
}
