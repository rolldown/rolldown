use std::path::PathBuf;

use rolldown::{Bundler, BundlerOptions, InputItem};
use rolldown_error::EventKind;

const CWD: &str = concat!(
  env!("CARGO_MANIFEST_DIR"),
  "/tests/rolldown/topics/source_phase_imports/written_marker_unloadable"
);

// A written `?phase=source` is a normal query, so these imports do not get a source module, and no
// plugin loads their ids.
#[tokio::test(flavor = "multi_thread")]
async fn written_marker_unloadable() {
  let Err(errors) = Bundler::new(BundlerOptions {
    input: Some(vec![InputItem { name: Some("main".into()), import: "./main.js".into() }]),
    cwd: Some(PathBuf::from(CWD)),
    ..Default::default()
  })
  .unwrap()
  .generate()
  .await
  else {
    panic!("the build should fail");
  };
  let messages = errors.iter().map(|error| error.to_diagnostic().to_string()).collect::<Vec<_>>();
  assert_eq!(errors.len(), 2, "{messages:#?}");
  assert!(
    errors.iter().all(|error| matches!(error.kind(), EventKind::UnloadableDependencyError)),
    "{messages:#?}"
  );
  for id in ["add.wasm?phase=source", "dep.js?phase=source"] {
    assert!(
      messages.iter().any(|message| message.contains(&format!("Could not load {id}"))),
      "{messages:#?}"
    );
  }
}
