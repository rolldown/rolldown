use arcstr::ArcStr;
use oxc::{
  allocator::{Allocator, ReplaceWith},
  ast::{ast, builder::AstBuilder},
  ast_visit::{VisitJsMut, walk_js_mut},
  span::{SPAN, SourceType, Span},
};
use rolldown_ecmascript::{EcmaAst, EcmaCompiler, ast_allocator};
use rustc_hash::FxHashMap;
use serde_json::Value;

/// Parses a JSON module into its expression statement.
///
/// Set `room_for_exports` if the caller turns the top-level keys of this AST into exports in place.
/// Leave it unset if the AST is kept or copied first, because the room would stay unused.
pub fn parse_json_to_ecma_ast(
  source: &str,
  room_for_exports: bool,
) -> Result<EcmaAst, serde_json::Error> {
  match serde_json::from_str::<Value>(source) {
    Ok(value) => {
      let extra_bytes = if room_for_exports {
        json_exports_bytes(
          value.as_object().into_iter().flat_map(|obj| obj.keys().map(String::len)),
        )
      } else {
        0
      };
      Ok(json_value_to_sized_ecma_ast(&value, extra_bytes))
    }
    Err(error) => parse_json_with_surrogates(source, error),
  }
}

#[cold]
fn parse_json_with_surrogates(
  source: &str,
  error: serde_json::Error,
) -> Result<EcmaAst, serde_json::Error> {
  // Validate a copy with surrogate escapes replaced by same-length scalar escapes. This keeps
  // serde_json's grammar and parser limits without requiring its UTF-8 strings to hold surrogates.
  // The copy is never emitted: the JavaScript parser below reads the original UTF-16 strings.
  // See internal-docs/json-modules/implementation.md.
  let mut validation_source = source.as_bytes().to_vec();
  let mut index = 0;
  while index + 1 < validation_source.len() {
    if validation_source[index] != b'\\' {
      index += 1;
      continue;
    }
    if validation_source[index + 1] == b'u'
      && index + 5 < validation_source.len()
      && matches!(validation_source[index + 2], b'd' | b'D')
      && matches!(validation_source[index + 3], b'8'..=b'9' | b'a'..=b'f' | b'A'..=b'F')
      && validation_source[index + 4..index + 6].iter().all(u8::is_ascii_hexdigit)
    {
      validation_source[index + 2] = b'e';
    }
    // Consume the escaped character as well, so \\ud800 remains a literal backslash and text.
    index += 2;
  }
  if serde_json::from_slice::<Value>(&validation_source).is_err() {
    return Err(error);
  }
  let Ok(mut ast) = EcmaCompiler::parse_expr_as_program("", source, SourceType::default()) else {
    return Err(error);
  };
  // SAFETY: The normalizer rebuilds properties with the program allocator.
  unsafe { ast.program_cell_mut() }.with_mut(|fields| {
    JsonNormalizer { allocator: fields.allocator }.visit_program(fields.program);
  });
  Ok(ast)
}

struct JsonNormalizer<'a> {
  allocator: &'a Allocator,
}

impl<'a> VisitJsMut<'a> for JsonNormalizer<'a> {
  fn visit_span(&mut self, span: &mut Span) {
    *span = SPAN;
  }

  fn visit_object_expression(&mut self, object: &mut ast::ObjectExpression<'a>) {
    walk_js_mut::walk_object_expression(self, object);
    let properties =
      std::mem::replace(&mut object.properties, oxc::allocator::Vec::new_in(&self.allocator));
    let mut indices = FxHashMap::default();
    for mut property in properties {
      let ast::ObjectPropertyKind::ObjectProperty(object_property) = &mut property else {
        unreachable!("JSON objects only contain properties");
      };
      let ast::PropertyKey::StaticStringLiteral(key) = &object_property.key else {
        unreachable!("JSON property names are strings");
      };
      let name = key.value;
      // JSON.parse creates an own data property, including for escaped __proto__ spellings.
      if name == "__proto__" {
        object_property.key.replace_with(|key| {
          let ast::PropertyKey::StaticStringLiteral(key) = key else { unreachable!() };
          ast::PropertyKey::StringLiteral(key)
        });
      }
      if let Some(&index) = indices.get(&name) {
        // Duplicate keys retain their first insertion position and their last value.
        object.properties[index] = property;
      } else {
        indices.insert(name, object.properties.len());
        object.properties.push(property);
      }
    }
  }
}

/// Converts a `serde_json::Value` to an `EcmaAst`.
///
/// The resulting AST contains a single expression statement with the JSON value
/// converted to its JavaScript AST equivalent.
///
/// # Arguments
/// * `value` - The JSON value to convert
///
/// # Returns
/// An `EcmaAst` containing the converted program
///
/// # Example
/// ```ignore
/// use serde_json::json;
/// use rolldown_common::json_value_to_ecma_ast;
///
/// let value = json!({"name": "test", "count": 42});
/// let ast = json_value_to_ecma_ast(&value);
/// ```
pub fn json_value_to_ecma_ast(value: &Value) -> EcmaAst {
  json_value_to_sized_ecma_ast(value, 0)
}

fn json_value_to_sized_ecma_ast(value: &Value, extra_bytes: usize) -> EcmaAst {
  let source = ArcStr::from("");
  // The incremental cache keeps this arena. An arena that grows on demand can end up half empty.
  let allocator = ast_allocator(json_program_bytes(value) + extra_bytes);

  // SAFETY: Every JSON node is constructed with the supplied allocator.
  unsafe {
    EcmaAst::from_allocator_and_source(source, allocator, |allocator| {
      let builder = AstBuilder::new_fresh(allocator);
      let expr = json_value_to_expression(value, &builder);
      let stmt = oxc::ast::ast::Statement::new_expression_statement(SPAN, expr, &builder);

      oxc::ast::ast::Program::new(
        SPAN,
        SourceType::default().with_module(true),
        "",
        [],
        None,
        [],
        [stmt],
        &builder,
      )
    })
  }
}

/// Estimates the arena bytes that the link stage allocates to turn the top-level keys of a JSON
/// module into exports.
///
/// Each key becomes a `var` declaration, a reference, and an export specifier. These nodes take
/// about 360 bytes and copy the key up to five times. The module wrapper takes a constant size.
pub fn json_exports_bytes(key_lens: impl Iterator<Item = usize>) -> usize {
  const WRAPPER_BYTES: usize = 1024;
  const NODE_BYTES_PER_KEY: usize = 360;
  const COPIES_PER_KEY: usize = 5;
  WRAPPER_BYTES + key_lens.map(|len| NODE_BYTES_PER_KEY + COPIES_PER_KEY * len).sum::<usize>()
}

/// Returns the arena bytes that `json_value_to_ecma_ast` needs for `value`.
fn json_program_bytes(value: &Value) -> usize {
  size_of::<ast::Statement>() + size_of::<ast::ExpressionStatement>() + json_expression_bytes(value)
}

/// Returns the arena bytes that `json_value_to_expression` allocates for `value`. Each case must
/// list the same nodes as the conversion.
fn json_expression_bytes(value: &Value) -> usize {
  // The next node is aligned to 8 bytes.
  let string_bytes = |s: &str| size_of::<ast::StringLiteral>() + s.len().next_multiple_of(8);
  match value {
    Value::Null => size_of::<ast::NullLiteral>(),
    Value::Bool(_) => size_of::<ast::BooleanLiteral>(),
    Value::Number(_) => size_of::<ast::NumericLiteral>(),
    Value::String(s) => string_bytes(s),
    Value::Array(arr) => {
      size_of::<ast::ArrayExpression>()
        + size_of::<ast::ArrayExpressionElement>() * arr.len()
        + arr.iter().map(json_expression_bytes).sum::<usize>()
    }
    Value::Object(obj) => {
      let property_bytes = size_of::<ast::ObjectPropertyKind>() + size_of::<ast::ObjectProperty>();
      size_of::<ast::ObjectExpression>()
        + property_bytes * obj.len()
        + obj.iter().map(|(key, val)| string_bytes(key) + json_expression_bytes(val)).sum::<usize>()
    }
  }
}

/// Converts a `serde_json::Value` to an oxc `Expression`.
///
/// This is useful when you need just the expression without wrapping it in a program.
///
/// # Arguments
/// * `value` - The JSON value to convert
/// * `builder` - The AST builder to use for node creation
///
/// # Returns
/// An `Expression` representing the JSON value
pub fn json_value_to_expression<'a>(
  value: &Value,
  builder: &AstBuilder<'a>,
) -> oxc::ast::ast::Expression<'a> {
  match value {
    Value::Null => oxc::ast::ast::Expression::new_null_literal(SPAN, builder),

    Value::Bool(b) => oxc::ast::ast::Expression::new_boolean_literal(SPAN, *b, builder),

    Value::Number(n) => {
      // A JSON number string is always a valid f64 literal, so parsing it never fails:
      // in-range values parse exactly (large integers may lose precision, like JS
      // `JSON.parse`), and out-of-range values like `1e400` saturate to a correctly
      // signed `±Infinity`. `as_f64` can't be used here because it filters out those
      // non-finite results and returns `None`, which is what used to panic.
      let f = n.as_str().parse::<f64>().expect("a JSON number is always a valid f64 literal");
      oxc::ast::ast::Expression::new_numeric_literal(SPAN, f, None, builder)
    }

    Value::String(s) => oxc::ast::ast::Expression::new_string_literal(
      SPAN,
      oxc::ast::ast::Str::from_str_in(s, builder),
      None,
      builder,
    ),

    Value::Array(arr) => {
      let elements = oxc::allocator::Vec::from_iter_in(
        arr.iter().map(|item| {
          let expr = json_value_to_expression(item, builder);
          oxc::ast::ast::ArrayExpressionElement::from(expr)
        }),
        builder,
      );
      oxc::ast::ast::Expression::new_array_expression(SPAN, elements, builder)
    }

    Value::Object(obj) => {
      let properties = oxc::allocator::Vec::from_iter_in(
        obj.iter().map(|(key, val)| {
          let literal = ast::StringLiteral::boxed(
            SPAN,
            oxc::ast::ast::Str::from_str_in(key, builder),
            None,
            builder,
          );
          // A computed key preserves JSON's own __proto__ data property.
          let key_expr = if key == "__proto__" {
            ast::PropertyKey::StringLiteral(literal)
          } else {
            ast::PropertyKey::StaticStringLiteral(literal)
          };
          let value_expr = json_value_to_expression(val, builder);

          oxc::ast::ast::ObjectPropertyKind::new_object_property(
            SPAN, key_expr, value_expr, false, // shorthand
            builder,
          )
        }),
        builder,
      );
      oxc::ast::ast::Expression::new_object_expression(SPAN, properties, builder)
    }
  }
}

#[cfg(test)]
mod tests {
  use insta::assert_snapshot;
  use oxc::codegen::Codegen;

  use super::*;

  #[test]
  fn test_json_string_code_units() {
    for (json, expected) in [
      (r#""\ud800""#, vec![0xd800]),
      (r#""\uD8aF""#, vec![0xd8af]),
      (r#""\udfff""#, vec![0xdfff]),
      (r#""\uDfFf""#, vec![0xdfff]),
      (r#""\ud800\ud800\udc00""#, vec![0xd800, 0xd800, 0xdc00]),
      (r#""\ud83d\ude00""#, vec![0xd83d, 0xde00]),
      (r#""\\ud800""#, "\\ud800".encode_utf16().collect()),
    ] {
      let mut ast = parse_json_to_ecma_ast(json, false).unwrap();
      let oxc::ast::ast::Statement::ExpressionStatement(statement) = &ast.program().body[0] else {
        panic!("JSON must produce an expression statement");
      };
      let oxc::ast::ast::Expression::StringLiteral(string) = &statement.expression else {
        panic!("JSON string must produce a string literal");
      };
      assert_eq!(string.value.encode_utf16().collect::<Vec<_>>(), expected, "{json}");
    }
  }

  #[test]
  fn test_json_surrogate_keys_and_duplicate_properties() {
    let mut ast = parse_json_to_ecma_ast(
      r#"{"\ud800":1,"kept":true,"\uD800":2,"\u005f_proto__":0,"__proto__":{"text":"\udfff"}}"#,
      false,
    )
    .unwrap();
    let ast::Statement::ExpressionStatement(statement) = &ast.program().body[0] else {
      panic!("JSON must produce an expression statement");
    };
    let ast::Expression::ObjectExpression(object) = &statement.expression else {
      panic!("JSON object must produce an object expression");
    };
    let properties =
      object.properties.iter().map(|property| property.as_property().unwrap()).collect::<Vec<_>>();
    assert_eq!(properties.len(), 3);
    let ast::PropertyKey::StaticStringLiteral(first_key) = &properties[0].key else {
      panic!("JSON property names must remain strings");
    };
    assert_eq!(first_key.value.encode_utf16().collect::<Vec<_>>(), [0xd800]);
    let ast::Expression::NumericLiteral(number) = &properties[0].value else {
      panic!("the last duplicate value must survive");
    };
    assert_eq!(number.value.to_bits(), 2.0_f64.to_bits());
    assert!(properties[1].key.is_specific_literal_name("kept"));
    assert!(
      matches!(&properties[2].key, ast::PropertyKey::StringLiteral(key) if key.value == "__proto__")
    );
  }

  #[test]
  fn test_json_overwritten_surrogate_values() {
    for json in [r#"{"value":"\ud800","value":1}"#, r#"{"value":{"nested":["\udfff"]},"value":1}"#]
    {
      let mut ast = parse_json_to_ecma_ast(json, false).unwrap();
      assert_eq!(Codegen::new().build(ast.program()).code, "({ \"value\": 1 });\n");
    }
  }

  #[test]
  fn test_json_surrogates_do_not_allow_javascript_syntax() {
    for json in [
      r#"{"text":"\ud800",}"#,
      r#"{"text":"\ud800","value":undefined}"#,
      r#"{"text":"\ud800","value":NaN}"#,
      r#"{"text":"\ud800","value":Infinity}"#,
      r#"{"text":"\ud800","value":+1}"#,
      r#"{"text":"\ud800","value":01}"#,
      r#"{"text":"\ud800","value":0x1}"#,
      r#"{"text":"\ud800","value":'single quotes'}"#,
      r#"{"text":"\ud800", unquoted:1}"#,
      r#"{"text":"\ud800", /* comment */ "value":1}"#,
      r#"{"text":"\ud800","value":()=>1}"#,
      r#"["\ud800",,1]"#,
      r#"("\ud800")"#,
      r#""\ud800"; null"#,
      r#""\ud800\q""#,
      r#""\ud800\uZZZZ""#,
      r#""\ud800\uD8GG""#,
      "\"\\ud800\n\"",
    ] {
      assert!(parse_json_to_ecma_ast(json, false).is_err(), "must reject {json:?}");
    }
  }

  #[test]
  fn test_json_other_parse_errors_are_preserved() {
    for value in ["0", r#""\ud800""#] {
      let json = format!("{}{value}{}", "[".repeat(150), "]".repeat(150));
      assert_eq!(
        parse_json_to_ecma_ast(&json, false).unwrap_err().to_string(),
        serde_json::from_str::<Value>(&json).unwrap_err().to_string()
      );
    }
  }

  /// The estimate must cover the whole AST, or the arena adds a chunk of twice its size. It must
  /// also not waste space, because the incremental cache keeps the arena.
  #[test]
  fn test_arena_size_matches_the_ast() {
    let entries = (0..200)
      .map(|i| (format!("page.title.{i}"), format!("A translated sentence {i}").into()))
      .collect::<serde_json::Map<_, _>>();
    for value in [
      serde_json::json!(null),
      serde_json::json!([true, false, null, -1, 1.5, "", "a", "12345678", [], {}]),
      serde_json::json!({ "__proto__": 1, "nested": [{ "id": 1, "tags": ["a", "b"] }], "": "x" }),
      Value::Object(entries),
    ] {
      let used = json_value_to_ecma_ast(&value).arena_used_bytes();
      let estimate = json_program_bytes(&value);
      assert!(used <= estimate, "{used} bytes used, {estimate} estimated for {value}");
      // Only the padding of strings can be left over.
      assert!(estimate - used <= estimate / 10, "{used} bytes used, {estimate} estimated");
    }
  }

  fn to_code(value: &Value) -> String {
    let mut ast = json_value_to_ecma_ast(value);
    Codegen::new().build(ast.program()).code
  }

  #[test]
  fn test_primitives() {
    assert_snapshot!(to_code(&serde_json::json!(null)), @"null;");
    assert_snapshot!(to_code(&serde_json::json!(true)), @"true;");
    assert_snapshot!(to_code(&serde_json::json!(false)), @"false;");
    assert_snapshot!(to_code(&serde_json::json!(42)), @"42;");
    assert_snapshot!(to_code(&serde_json::json!(3.5)), @"3.5;");
    assert_snapshot!(to_code(&serde_json::json!(-17)), @"-17;");
    assert_snapshot!(to_code(&serde_json::json!(0)), @"0;");
    assert_snapshot!(to_code(&serde_json::json!("hello")), @r#"("hello");"#);
    assert_snapshot!(to_code(&serde_json::json!("")), @r#"("");"#);
    assert_snapshot!(to_code(&serde_json::json!("with \"quotes\"")), @r#"("with \"quotes\"");"#);
  }

  /// Large integers beyond MAX_SAFE_INTEGER lose precision when parsed as f64.
  /// This matches JavaScript's `JSON.parse` behavior:
  /// `JSON.parse('{ "v": 9007199254740995 }').v` returns `9007199254740996`
  #[test]
  fn test_large_integer_precision_loss() {
    // 9007199254740995 is beyond Number.MAX_SAFE_INTEGER (2^53 - 1 = 9007199254740991)
    // When parsed as f64 and back, it becomes 9007199254740996
    let json: Value = serde_json::from_str(r#"{ "v": 9007199254740995 }"#).unwrap();
    assert_snapshot!(to_code(&json), @r#"({ "v": 0x20000000000004 });"#);
  }

  /// Regression test: numbers outside f64's finite range must not panic. With serde_json's
  /// `arbitrary_precision` feature they parse successfully but `as_f64` returns `None`; we
  /// saturate to a correctly-signed `±Infinity`, matching JS
  /// `JSON.parse('{ "v": 1e400 }').v === Infinity`.
  #[test]
  fn test_out_of_range_number_saturates_to_infinity() {
    let json: Value = serde_json::from_str(r#"{ "pos": 1e400, "neg": -1e400 }"#).unwrap();
    assert_snapshot!(to_code(&json), @r#"
    ({
    	"pos": 1e400,
    	"neg": -1e400
    });
    "#);
  }

  #[test]
  fn test_array() {
    assert_snapshot!(to_code(&serde_json::json!([])), @"[];");
    assert_snapshot!(to_code(&serde_json::json!([1, 2, 3])), @r"
    [
    	1,
    	2,
    	3
    ];
    ");
    assert_snapshot!(to_code(&serde_json::json!(["a", "b"])), @r#"["a", "b"];"#);
    assert_snapshot!(to_code(&serde_json::json!([1, "mixed", true, null])), @r#"
    [
    	1,
    	"mixed",
    	true,
    	null
    ];
    "#);
  }

  #[test]
  fn test_object() {
    assert_snapshot!(to_code(&serde_json::json!({})), @"({});");
    assert_snapshot!(to_code(&serde_json::json!({"a": 1})), @r#"({ "a": 1 });"#);
    assert_snapshot!(to_code(&serde_json::json!({"key with spaces": 1})), @r#"({ "key with spaces": 1 });"#);
    assert_snapshot!(to_code(&serde_json::json!({"true": 1})), @r#"({ "true": 1 });"#);
    // Note: serde_json deduplicates keys, keeping the last value
    assert_snapshot!(to_code(&serde_json::from_str::<Value>(r#"{"a": 1, "a": 2}"#).unwrap()), @r#"({ "a": 2 });"#);
  }

  /// Regression test for https://github.com/vitejs/vite/issues/21982
  #[test]
  fn test_float_17_significant_digits() {
    let inputs = [
      114.351_437_992_579_97_f64,
      406.314_867_132_489_95_f64,
      163.414_980_184_984_98_f64,
      364.094_987_249_009_9_f64,
    ];
    let json: Value = serde_json::from_str(
      r"[114.35143799257997, 406.31486713248995, 163.41498018498498, 364.09498724900986]",
    )
    .unwrap();
    let code: String = to_code(&json).chars().filter(|c| !c.is_whitespace()).collect();
    let expected = format!("[{}];", inputs.map(|v| v.to_string()).join(","));
    assert_eq!(code, expected);
  }

  #[test]
  fn test_nested() {
    assert_snapshot!(to_code(&serde_json::json!({
      "name": "test",
      "values": [1, 2, 3],
      "nested": {
        "deep": true
      }
    })), @r#"
    ({
    	"name": "test",
    	"values": [
    		1,
    		2,
    		3
    	],
    	"nested": { "deep": true }
    });
    "#);
  }
}
