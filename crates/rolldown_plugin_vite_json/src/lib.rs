mod utils;

use std::borrow::Cow;

use json_escape_simd::escape;
use rolldown_common::{ModuleType, parse_json_to_ecma_ast};
use rolldown_plugin::{HookTransformOutput, HookUsage, Plugin, PluginHookMeta};
use rolldown_plugin_utils::{constants, is_special_query, json_to_esm};
use rolldown_sourcemap::SourceMap;
use rolldown_utils::concat_string;
use serde_json::Value;

#[derive(Debug, Default)]
pub struct ViteJsonPlugin {
  pub minify: bool,
  pub named_exports: bool,
  pub stringify: ViteJsonPluginStringify,
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ViteJsonPluginStringify {
  #[default]
  Auto,
  True,
  False,
}

impl Plugin for ViteJsonPlugin {
  const META: rolldown_plugin::PluginMeta<'static> =
    rolldown_plugin::PluginMeta::builtin("Converts JSON imports into ES modules.");

  fn name(&self) -> Cow<'static, str> {
    Cow::Borrowed("builtin:vite-json")
  }

  async fn transform(
    &self,
    _ctx: rolldown_plugin::SharedTransformPluginContext,
    args: &rolldown_plugin::HookTransformArgs<'_>,
  ) -> rolldown_plugin::HookTransformReturn {
    if *args.module_type != ModuleType::Json
      || !utils::is_json_ext(args.id)
      || is_special_query(args.id)
    {
      return Ok(None);
    }

    let code = rolldown_plugin_utils::strip_bom(args.code);

    let named_exports = self.named_exports && args.attributes.get("type") != Some("json");
    let is_name_exports = named_exports && code.trim_start().starts_with('{');
    let is_stringify = self.stringify != ViteJsonPluginStringify::False
      && (self.stringify == ViteJsonPluginStringify::True
        || code.len() > constants::THRESHOLD_SIZE);
    if !is_name_exports && is_stringify {
      let json = if self.minify {
        // TODO(perf): find better way than https://github.com/rolldown/vite/blob/3bf86e3f/packages/vite/src/node/plugins/json.ts#L55-L57
        match serde_json::from_str::<Value>(code) {
          Ok(value) => Cow::Owned(serde_json::to_string(&value)?),
          Err(_) => {
            // Validate lone-surrogate JSON without forcing its strings through UTF-8. Keeping
            // the raw text lets JSON.parse preserve every UTF-16 code unit at runtime.
            parse_json_to_ecma_ast(code)?;
            Cow::Borrowed(code)
          }
        }
      } else {
        Cow::Borrowed(code)
      };

      let json = escape(&json);
      return Ok(Some(HookTransformOutput {
        code: Some(concat_string!("export default /*#__PURE__*/ JSON.parse(", json, ")")),
        map: SourceMap::default().into(),
        module_type: Some(ModuleType::Js),
        ..Default::default()
      }));
    }

    Ok(Some(HookTransformOutput {
      code: Some(json_to_esm(code, named_exports)?),
      map: SourceMap::default().into(),
      module_type: Some(ModuleType::Js),
      ..Default::default()
    }))
  }

  fn transform_meta(&self) -> Option<PluginHookMeta> {
    Some(PluginHookMeta { order: None, cache: Some(true) })
  }

  fn register_hook_usage(&self) -> rolldown_plugin::HookUsage {
    HookUsage::Transform
  }
}
