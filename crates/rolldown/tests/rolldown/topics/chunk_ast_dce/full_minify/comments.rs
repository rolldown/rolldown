use rolldown::{Bundler, BundlerOptions, InputItem};
use rolldown_common::{
  CommentsOptions, Output, RawCompressOptions, RawMinifyOptions, RawMinifyOptionsDetailed,
};

#[tokio::test(flavor = "multi_thread")]
async fn comment_policy() {
  for minify in [
    RawMinifyOptions::DeadCodeEliminationOnly,
    RawMinifyOptions::Bool(true),
    RawMinifyOptions::Object(RawMinifyOptionsDetailed {
      mangle: None,
      mangle_properties: None,
      compress: Some(RawCompressOptions::default()),
      remove_whitespace: false,
      ascii_only: false,
    }),
  ] {
    for legal in [false, true] {
      for annotation in [false, true] {
        for jsdoc in [false, true] {
          let mut bundler = Bundler::new(BundlerOptions {
            input: Some(vec![InputItem {
              name: Some("comments".into()),
              import: "./comments.js".into(),
            }]),
            cwd: Some(
              concat!(
                env!("CARGO_MANIFEST_DIR"),
                "/tests/rolldown/topics/chunk_ast_dce/full_minify"
              )
              .into(),
            ),
            minify: Some(minify.clone()),
            comments: Some(CommentsOptions { legal, annotation, jsdoc }),
            ..Default::default()
          })
          .unwrap();
          let output = bundler.generate().await.unwrap();
          let chunk = output
            .assets
            .iter()
            .find_map(|asset| match asset {
              Output::Chunk(chunk) => Some(chunk),
              Output::Asset(_) => None,
            })
            .unwrap();
          let code = &chunk.code;
          assert!(!code.contains("ordinary-marker"), "{minify:?}: {code}");
          assert_eq!(code.contains("legal-marker"), legal, "{minify:?}: {code}");
          let whitespace = matches!(minify, RawMinifyOptions::Bool(true));
          assert_eq!(code.contains("jsdoc-marker"), jsdoc && !whitespace, "{minify:?}: {code}");
          assert_eq!(code.contains("@vite-ignore"), annotation, "{minify:?}: {code}");
          assert!(
            !code.contains("externalPureCall"),
            "pure calls must be removed even when annotation comments are hidden: {code}"
          );
        }
      }
    }
  }
}

/// A module that starts with a legal comment starts a new line in whitespace-minified output, as
/// when the joined chunk text was reparsed and printed: the printer puts a leading comment that
/// was on its own line on a new line.
#[tokio::test(flavor = "multi_thread")]
async fn legal_comment_at_module_start_starts_a_line() {
  for sourcemap in [None, Some(rolldown_common::SourceMapType::File)] {
    let mut bundler = Bundler::new(BundlerOptions {
      input: Some(vec![InputItem {
        name: Some("legal".into()),
        import: "./legal_entry.js".into(),
      }]),
      cwd: Some(
        concat!(env!("CARGO_MANIFEST_DIR"), "/tests/rolldown/topics/chunk_ast_dce/full_minify")
          .into(),
      ),
      minify: Some(RawMinifyOptions::Bool(true)),
      comments: Some(CommentsOptions { legal: true, annotation: true, jsdoc: false }),
      sourcemap,
      ..Default::default()
    })
    .unwrap();
    let output = bundler.generate().await.unwrap();
    let code = output
      .assets
      .iter()
      .find_map(|asset| match asset {
        Output::Chunk(chunk) => Some(&chunk.code),
        Output::Asset(_) => None,
      })
      .unwrap();
    // The output of a print of the reparsed joined chunk text.
    assert!(
      code.starts_with("function e(){return 1}\n/*! @license b */\nfunction t(){return 2}export{"),
      "{code}"
    );
  }
}
