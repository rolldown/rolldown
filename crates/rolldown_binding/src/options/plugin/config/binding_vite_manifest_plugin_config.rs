use std::sync::Arc;

use rolldown_plugin_vite_manifest::{IsLegacyFn, ViteManifestPlugin};
use rustc_hash::FxHashMap;

use crate::types::{
  binding_normalized_options::BindingNormalizedOptions,
  js_callback::{JsCallback, JsCallbackExt as _, JsCallbackResultExt as _},
};

#[napi_derive::napi(object, object_to_js = false)]
pub struct BindingViteManifestPluginConfig {
  pub root: String,
  pub out_path: String,
  pub keep_virtual_ids: Option<bool>,
  #[napi(ts_type = "(args: BindingNormalizedOptions) => boolean")]
  pub is_legacy: Option<JsCallback<BindingNormalizedOptions, bool>>,
  #[napi(ts_type = "() => Record<string, string>")]
  pub css_entries: JsCallback<(), FxHashMap<String, String>>,
}

impl From<BindingViteManifestPluginConfig> for ViteManifestPlugin {
  fn from(value: BindingViteManifestPluginConfig) -> Self {
    Self {
      root: value.root,
      out_path: value.out_path,
      keep_virtual_ids: value.keep_virtual_ids.unwrap_or_default(),
      is_legacy: value.is_legacy.map(|cb| -> Arc<IsLegacyFn> {
        Arc::new(move |opts| {
          let opts = Arc::clone(opts);
          let is_legacy_fn = Arc::clone(&cb);
          Box::pin(async move {
            is_legacy_fn
              .invoke_async(BindingNormalizedOptions::new(opts))
              .await
              .context("viteManifest isLegacy option")
              .map_err(anyhow::Error::from)
          })
        })
      }),
      css_entries: Arc::new(move || {
        let css_entries_fn = Arc::clone(&value.css_entries);
        Box::pin(async move {
          css_entries_fn
            .invoke_async(())
            .await
            .context("viteManifest cssEntries option")
            .map_err(anyhow::Error::from)
        })
      }),
    }
  }
}
