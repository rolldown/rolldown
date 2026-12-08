use crate::types::bundle_output::BundleOutput;
use rolldown_common::BundleMode;
#[cfg(feature = "experimental")]
use rolldown_common::ScanMode;
use rolldown_error::BuildResult;

use super::bundler::Bundler;

impl Bundler {
  // `&mut self` is required (not `&self`) to keep the returned future `Send`,
  // since `Bundler` is `!Sync` and `&Bundler` across an `.await` would be `!Send`.
  #[expect(clippy::needless_pass_by_ref_mut)]
  async fn ensure_last_bundle_closed(&mut self) -> BuildResult<()> {
    if let Some(handle) = &self.last_bundle_handle {
      let result = handle.close().await;
      handle.finish();
      result?;
    }
    Ok(())
  }

  #[tracing::instrument(level = "debug", skip_all, parent = &self.session.span)]
  pub async fn write(&mut self) -> BuildResult<BundleOutput> {
    self.create_error_if_closed()?;
    self.ensure_last_bundle_closed().await?;
    // TODO: hyf0: Bad code smell: this overlaps with `incremental_write/xxx` APIs.
    #[cfg(feature = "experimental")]
    if self.options.experimental.is_incremental_build_enabled() {
      return self.incremental_write(ScanMode::Full).await;
    }
    let bundle = self.bundle_factory.create_bundle(BundleMode::FullBuild, None)?;
    bundle.write().await
  }

  #[tracing::instrument(level = "debug", skip_all, parent = &self.session.span)]
  pub async fn generate(&mut self) -> BuildResult<BundleOutput> {
    self.create_error_if_closed()?;
    self.ensure_last_bundle_closed().await?;
    #[cfg(feature = "experimental")]
    if self.options.experimental.is_incremental_build_enabled() {
      return self.incremental_generate(ScanMode::Full).await;
    }
    let bundle = self.bundle_factory.create_bundle(BundleMode::FullBuild, None)?;
    bundle.generate().await
  }

  #[tracing::instrument(target = "devtool", level = "debug", skip_all)]
  #[cfg(feature = "experimental")]
  pub async fn scan(&mut self) -> BuildResult<()> {
    self.create_error_if_closed()?;
    self.ensure_last_bundle_closed().await?;
    let bundle = self.bundle_factory.create_bundle(BundleMode::FullBuild, None)?;
    bundle.scan().await?;
    Ok(())
  }

  /// Close the bundler and its last bundle handle, if present.
  #[tracing::instrument(level = "debug", skip_all)]
  pub async fn close(&mut self) -> BuildResult<()> {
    if self.closed {
      return Ok(());
    }
    self.closed = true;
    // Incremental builds and the dev engine do not wait for the cache write of their last
    // build. Waiting here reports a failed write before the process can exit.
    if let Some(persistent_cache) = &self.bundle_factory.persistent_cache {
      persistent_cache.wait_for_flush(&self.bundle_factory.options).await;
    }
    if let Some(handle) = &self.last_bundle_handle {
      let result = handle.close_unless_closing().await;
      handle.finish();
      result?;
    }
    Ok(())
  }
}
