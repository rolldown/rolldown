use std::{
  borrow::Cow,
  path::PathBuf,
  sync::{Arc, Mutex},
};

use rolldown::{Bundler, BundlerOptions, InputItem, IsExternal, Platform};
use rolldown_common::{
  Output, ResolvedExternal,
  side_effects::{DeterminedSideEffects, HookSideEffects},
};
use rolldown_plugin::{
  HookBuildEndArgs, HookLoadArgs, HookLoadOutput, HookLoadReturn, HookNoopReturn,
  HookResolveIdArgs, HookResolveIdOutput, HookResolveIdReturn, HookUsage, Plugin, PluginContext,
  Pluginable, SharedLoadPluginContext,
};
use rolldown_std_utils::PathExt as _;

#[derive(Debug)]
struct VirtualModules {
  cwd: PathBuf,
  files: &'static [(&'static str, &'static str)],
}

impl VirtualModules {
  fn id(&self, name: &str) -> String {
    self.cwd.join(name).expect_to_str().to_string()
  }

  fn get(&self, name: &str) -> Option<&'static str> {
    self.files.iter().find_map(|&(file, code)| (file == name).then_some(code))
  }
}

impl Plugin for VirtualModules {
  fn name(&self) -> Cow<'static, str> {
    "virtual-modules".into()
  }

  fn register_hook_usage(&self) -> HookUsage {
    HookUsage::ResolveId | HookUsage::Load
  }

  async fn resolve_id(
    &self,
    _ctx: &PluginContext,
    args: &HookResolveIdArgs<'_>,
  ) -> HookResolveIdReturn {
    let name = args.specifier.strip_prefix("./").unwrap_or(args.specifier);
    if self.get(name).is_some() {
      return Ok(Some(HookResolveIdOutput::from_id(self.id(name))));
    }
    Ok(None)
  }

  async fn load(&self, _ctx: SharedLoadPluginContext, args: &HookLoadArgs<'_>) -> HookLoadReturn {
    let name = args
      .id
      .strip_prefix(self.cwd.expect_to_str())
      .unwrap_or(args.id)
      .trim_start_matches(['/', '\\']);
    if let Some(code) = self.get(name) {
      return Ok(Some(HookLoadOutput { code: code.into(), ..Default::default() }));
    }
    Ok(None)
  }
}

#[derive(Debug)]
struct BuiltinRewritePlugin {
  from: &'static str,
  to: &'static str,
  external: Option<ResolvedExternal>,
  side_effects: Option<HookSideEffects>,
}

impl Plugin for BuiltinRewritePlugin {
  fn name(&self) -> Cow<'static, str> {
    "builtin-rewrite".into()
  }

  fn register_hook_usage(&self) -> HookUsage {
    HookUsage::ResolveId
  }

  async fn resolve_id(
    &self,
    _ctx: &PluginContext,
    args: &HookResolveIdArgs<'_>,
  ) -> HookResolveIdReturn {
    if args.specifier == self.from {
      return Ok(Some(HookResolveIdOutput {
        id: self.to.into(),
        external: self.external,
        side_effects: self.side_effects,
        ..Default::default()
      }));
    }
    Ok(None)
  }
}

#[derive(Debug)]
struct InspectSideEffects {
  target_id: &'static str,
  seen: Arc<Mutex<Option<DeterminedSideEffects>>>,
  clear_to_null: bool,
}

impl Plugin for InspectSideEffects {
  fn name(&self) -> Cow<'static, str> {
    "inspect-side-effects".into()
  }

  fn register_hook_usage(&self) -> HookUsage {
    HookUsage::BuildEnd
  }

  async fn build_end(
    &self,
    ctx: &PluginContext,
    _args: Option<&HookBuildEndArgs<'_>>,
  ) -> HookNoopReturn {
    if self.clear_to_null {
      ctx.set_module_side_effects(self.target_id, None);
    }
    let from_getter = ctx.get_module_side_effects(self.target_id).await?;
    let from_info = ctx.get_module_info(self.target_id).and_then(|info| info.side_effects?.shown());
    assert_eq!(from_info, from_getter);
    *self.seen.lock().unwrap() = from_getter;
    Ok(())
  }
}

async fn run_build(
  platform: Platform,
  external: Option<IsExternal>,
  files: &'static [(&'static str, &'static str)],
  plugins: Vec<Arc<Pluginable>>,
) -> String {
  let cwd = std::env::current_dir().unwrap();
  let mut all_plugins: Vec<Arc<Pluginable>> =
    vec![Plugin::new_shared(VirtualModules { cwd: cwd.clone(), files })];
  all_plugins.extend(plugins);

  let mut bundler = Bundler::with_plugins(
    BundlerOptions {
      input: Some(vec![InputItem {
        name: Some("entry".to_string()),
        import: "entry.js".to_string(),
      }]),
      platform: Some(platform),
      external,
      ..Default::default()
    },
    all_plugins,
  )
  .unwrap();

  let output = bundler.generate().await.unwrap();
  output
    .assets
    .into_iter()
    .find_map(|output| match output {
      Output::Chunk(chunk) => Some(chunk.code.clone()),
      Output::Asset(_) => None,
    })
    .expect("the build should emit a chunk")
}

#[tokio::test(flavor = "multi_thread")]
async fn plugin_external_node_builtin_defaults_to_no_side_effects() {
  for external_variant in
    [ResolvedExternal::Bool(true), ResolvedExternal::Absolute, ResolvedExternal::Relative]
  {
    for target in ["node:zlib", "zlib"] {
      let seen = Arc::new(Mutex::new(None));
      let code = run_build(
        Platform::Node,
        None,
        &[("entry.js", "import 'virtual-zlib'; console.log('ok');")],
        vec![
          Plugin::new_shared(BuiltinRewritePlugin {
            from: "virtual-zlib",
            to: target,
            external: Some(external_variant),
            side_effects: None,
          }),
          Plugin::new_shared(InspectSideEffects {
            target_id: target,
            seen: Arc::clone(&seen),
            clear_to_null: false,
          }),
        ],
      )
      .await;
      assert!(
        !code.contains(target),
        "unused {target} ({external_variant:?}) should be tree-shaken: {code}"
      );
      assert_eq!(*seen.lock().unwrap(), Some(DeterminedSideEffects::UserDefined(false)));
    }
  }
}

#[tokio::test(flavor = "multi_thread")]
async fn plugin_rewritten_builtin_matches_direct_builtin_regardless_of_order() {
  let direct_first = run_build(
    Platform::Node,
    None,
    &[
      ("entry.js", "import './direct.js'; import './rewritten.js'; console.log('ok');"),
      ("direct.js", "import 'node:zlib';"),
      ("rewritten.js", "import 'zlib';"),
    ],
    vec![Plugin::new_shared(BuiltinRewritePlugin {
      from: "zlib",
      to: "node:zlib",
      external: Some(ResolvedExternal::Bool(true)),
      side_effects: None,
    })],
  )
  .await;

  let rewritten_first = run_build(
    Platform::Node,
    None,
    &[
      ("entry.js", "import './rewritten.js'; import './direct.js'; console.log('ok');"),
      ("direct.js", "import 'node:zlib';"),
      ("rewritten.js", "import 'zlib';"),
    ],
    vec![Plugin::new_shared(BuiltinRewritePlugin {
      from: "zlib",
      to: "node:zlib",
      external: Some(ResolvedExternal::Bool(true)),
      side_effects: None,
    })],
  )
  .await;

  assert!(!direct_first.contains("node:zlib"), "{direct_first}");
  assert_eq!(direct_first, rewritten_first);
}

#[tokio::test(flavor = "multi_thread")]
async fn plugin_returned_builtin_matched_by_external_option_defaults_to_no_side_effects() {
  let seen = Arc::new(Mutex::new(None));
  let code = run_build(
    Platform::Node,
    Some(IsExternal::from(vec!["node:zlib".to_string()])),
    &[("entry.js", "import 'virtual-zlib'; console.log('ok');")],
    vec![
      Plugin::new_shared(BuiltinRewritePlugin {
        from: "virtual-zlib",
        to: "node:zlib",
        external: None,
        side_effects: None,
      }),
      Plugin::new_shared(InspectSideEffects {
        target_id: "node:zlib",
        seen: Arc::clone(&seen),
        clear_to_null: false,
      }),
    ],
  )
  .await;

  assert!(!code.contains("node:zlib"), "unused node:zlib should be tree-shaken: {code}");
  assert_eq!(*seen.lock().unwrap(), Some(DeterminedSideEffects::UserDefined(false)));
}

#[tokio::test(flavor = "multi_thread")]
async fn explicit_plugin_module_side_effects_is_respected_on_node_builtin() {
  // Explicit `moduleSideEffects: true` keeps the side-effect-only import.
  let seen_true = Arc::new(Mutex::new(None));
  let code_true = run_build(
    Platform::Node,
    None,
    &[("entry.js", "import 'virtual-zlib'; console.log('ok');")],
    vec![
      Plugin::new_shared(BuiltinRewritePlugin {
        from: "virtual-zlib",
        to: "node:zlib",
        external: Some(ResolvedExternal::Bool(true)),
        side_effects: Some(HookSideEffects::True),
      }),
      Plugin::new_shared(InspectSideEffects {
        target_id: "node:zlib",
        seen: Arc::clone(&seen_true),
        clear_to_null: false,
      }),
    ],
  )
  .await;
  assert!(code_true.contains("node:zlib"), "explicit true must keep import: {code_true}");
  assert_eq!(*seen_true.lock().unwrap(), Some(DeterminedSideEffects::UserDefined(true)));

  // Explicit `moduleSideEffects: 'no-treeshake'` keeps the side-effect-only import.
  let seen_no_ts = Arc::new(Mutex::new(None));
  let code_no_ts = run_build(
    Platform::Node,
    None,
    &[("entry.js", "import 'virtual-zlib'; console.log('ok');")],
    vec![
      Plugin::new_shared(BuiltinRewritePlugin {
        from: "virtual-zlib",
        to: "node:zlib",
        external: Some(ResolvedExternal::Bool(true)),
        side_effects: Some(HookSideEffects::NoTreeshake),
      }),
      Plugin::new_shared(InspectSideEffects {
        target_id: "node:zlib",
        seen: Arc::clone(&seen_no_ts),
        clear_to_null: false,
      }),
    ],
  )
  .await;
  assert!(code_no_ts.contains("node:zlib"), "explicit no-treeshake must keep import: {code_no_ts}");
  assert_eq!(*seen_no_ts.lock().unwrap(), Some(DeterminedSideEffects::NoTreeshake));

  // Explicit `moduleSideEffects: false` drops the side-effect-only import.
  let seen_false = Arc::new(Mutex::new(None));
  let code_false = run_build(
    Platform::Node,
    None,
    &[("entry.js", "import 'virtual-zlib'; console.log('ok');")],
    vec![
      Plugin::new_shared(BuiltinRewritePlugin {
        from: "virtual-zlib",
        to: "node:zlib",
        external: Some(ResolvedExternal::Bool(true)),
        side_effects: Some(HookSideEffects::False),
      }),
      Plugin::new_shared(InspectSideEffects {
        target_id: "node:zlib",
        seen: Arc::clone(&seen_false),
        clear_to_null: false,
      }),
    ],
  )
  .await;
  assert!(!code_false.contains("node:zlib"), "explicit false must drop import: {code_false}");
  assert_eq!(*seen_false.lock().unwrap(), Some(DeterminedSideEffects::UserDefined(false)));

  // Clearing an explicit `true` via `null` falls back to the Node builtin default (`false`).
  let seen_cleared = Arc::new(Mutex::new(None));
  let code_cleared = run_build(
    Platform::Node,
    None,
    &[("entry.js", "import 'virtual-zlib'; console.log('ok');")],
    vec![
      Plugin::new_shared(BuiltinRewritePlugin {
        from: "virtual-zlib",
        to: "node:zlib",
        external: Some(ResolvedExternal::Bool(true)),
        side_effects: Some(HookSideEffects::True),
      }),
      Plugin::new_shared(InspectSideEffects {
        target_id: "node:zlib",
        seen: Arc::clone(&seen_cleared),
        clear_to_null: true,
      }),
    ],
  )
  .await;
  assert!(
    !code_cleared.contains("node:zlib"),
    "clearing to null must fall back to false: {code_cleared}"
  );
  assert_eq!(*seen_cleared.lock().unwrap(), Some(DeterminedSideEffects::UserDefined(false)));
}

#[tokio::test(flavor = "multi_thread")]
async fn non_node_platforms_keep_default_external_side_effects() {
  for platform in [Platform::Browser, Platform::Neutral] {
    // Plugin returning `{ id: "node:zlib", external: true }`
    let seen_plugin_ext = Arc::new(Mutex::new(None));
    let code_plugin_ext = run_build(
      platform,
      None,
      &[("entry.js", "import 'virtual-zlib'; console.log('ok');")],
      vec![
        Plugin::new_shared(BuiltinRewritePlugin {
          from: "virtual-zlib",
          to: "node:zlib",
          external: Some(ResolvedExternal::Bool(true)),
          side_effects: None,
        }),
        Plugin::new_shared(InspectSideEffects {
          target_id: "node:zlib",
          seen: Arc::clone(&seen_plugin_ext),
          clear_to_null: false,
        }),
      ],
    )
    .await;
    assert!(
      code_plugin_ext.contains("node:zlib"),
      "{platform:?} should keep node:zlib side effects: {code_plugin_ext}"
    );
    assert_eq!(*seen_plugin_ext.lock().unwrap(), Some(DeterminedSideEffects::UserDefined(true)));

    // Plugin returning `"node:zlib"` matched by `external` option
    let seen_opt_ext = Arc::new(Mutex::new(None));
    let code_opt_ext = run_build(
      platform,
      Some(IsExternal::from(vec!["node:zlib".to_string()])),
      &[("entry.js", "import 'virtual-zlib'; console.log('ok');")],
      vec![
        Plugin::new_shared(BuiltinRewritePlugin {
          from: "virtual-zlib",
          to: "node:zlib",
          external: None,
          side_effects: None,
        }),
        Plugin::new_shared(InspectSideEffects {
          target_id: "node:zlib",
          seen: Arc::clone(&seen_opt_ext),
          clear_to_null: false,
        }),
      ],
    )
    .await;
    assert!(
      code_opt_ext.contains("node:zlib"),
      "{platform:?} should keep node:zlib side effects: {code_opt_ext}"
    );
    assert_eq!(*seen_opt_ext.lock().unwrap(), Some(DeterminedSideEffects::UserDefined(true)));
  }
}
