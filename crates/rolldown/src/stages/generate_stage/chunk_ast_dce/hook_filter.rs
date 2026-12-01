//! Routes a chunk past its `renderChunk` hooks when their filters prove they cannot run on it.
//! See internal-docs/chunk-ast-minify/implementation.md ("Routing by hook filters").

use memchr::memmem;
use oxc::ast::ast::{
  BigIntLiteral, BindingIdentifier, Directive, Hashbang, IdentifierName, IdentifierReference,
  JSXIdentifier, JSXText, LabelIdentifier, PrivateIdentifier, RegExpLiteral, StringLiteral,
  TemplateElement,
};
use oxc::ast_visit::Visit;
use rolldown_utils::{
  filter_expression::{FilterExprKind, MaybeBool, filter_exprs_precheck, for_each_code_pattern},
  pattern_filter::StringOrRegex,
};

use super::owned::ChunkProgram;

/// Words the printer and the chunk renderers can emit that are not an AST atom or rendered glue:
/// keywords, contextual keywords, annotation comments and CommonJS interop. A literal inside one
/// of them could appear without coming from the chunk, so it proves nothing.
const PRINTER_WORDS: &[&str] = &[
  "as",
  "assert",
  "async",
  "await",
  "break",
  "case",
  "catch",
  "class",
  "const",
  "continue",
  "debugger",
  "default",
  "defer",
  "delete",
  "do",
  "else",
  "enum",
  "export",
  "exports",
  "extends",
  "false",
  "finally",
  "for",
  "from",
  "function",
  "get",
  "if",
  "import",
  "in",
  "instanceof",
  "let",
  "meta",
  "module",
  "new",
  "null",
  "of",
  "require",
  "return",
  "set",
  "source",
  "static",
  "super",
  "switch",
  "this",
  "throw",
  "true",
  "try",
  "typeof",
  "using",
  "var",
  "void",
  "while",
  "with",
  "yield",
  "use",
  "strict",
  "Object",
  "defineProperty",
  "Symbol",
  "toStringTag",
  "Module",
  "__esModule",
  "value",
  "__PURE__",
  "__NO_SIDE_EFFECTS__",
];

/// A literal whose absence from the chunk's sources, AST atoms and glue proves it is absent from
/// the printed chunk: identifier characters only (so a match cannot span two tokens or come from
/// re-escaping), not a possible number, and not part of a word the printer adds by itself.
fn is_provable_literal(literal: &[u8]) -> bool {
  !literal.is_empty()
    && literal.iter().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'$'))
    && !literal.iter().all(|b| b.is_ascii_hexdigit() || b"xXoObBnN_.".contains(b))
    && !PRINTER_WORDS.iter().any(|word| memmem::find(word.as_bytes(), literal).is_some())
}

/// Literals one of which every match of `pattern` contains, if all are provable.
fn provable_literals(pattern: &StringOrRegex) -> Option<Vec<Vec<u8>>> {
  let literals = match pattern {
    StringOrRegex::String(string) => vec![string.as_bytes().to_vec()],
    StringOrRegex::Regex(regex) => regex.prefix_literals()?,
  };
  literals.iter().all(|literal| is_provable_literal(literal)).then_some(literals)
}

/// The text a chunk's unminified render is made of, besides its module ASTs.
pub(super) struct ChunkText<'a> {
  pub glue: &'a [&'a str],
  pub programs: &'a [ChunkProgram],
}

/// Whether some `renderChunk` hook in `filters` (each `None` when the hook has no filter) may run
/// on the chunk's unminified render. `false` only when every filter is provably false on it.
pub(super) fn hooks_may_run(filters: &[(&[FilterExprKind], &str)], text: &ChunkText<'_>) -> bool {
  // Each code pattern with its literal indices, `None` when not provable.
  let mut patterns: Vec<(*const StringOrRegex, Option<Vec<usize>>)> = Vec::new();
  let mut needles: Vec<Vec<u8>> = Vec::new();
  for (exprs, _) in filters {
    for_each_code_pattern(exprs, &mut |pattern| {
      if patterns.iter().any(|(seen, _)| std::ptr::eq(*seen, pattern)) {
        return;
      }
      let indices = provable_literals(pattern).map(|literals| {
        literals
          .into_iter()
          .map(|literal| {
            needles.iter().position(|needle| *needle == literal).unwrap_or_else(|| {
              needles.push(literal);
              needles.len() - 1
            })
          })
          .collect()
      });
      patterns.push((std::ptr::from_ref(pattern), indices));
    });
  }
  let present = if needles.is_empty() { Vec::new() } else { find_needles(&needles, text) };
  let mut code = |pattern: &StringOrRegex| {
    let indices = patterns
      .iter()
      .find(|(seen, _)| std::ptr::eq(*seen, pattern))
      .and_then(|(_, indices)| indices.as_ref());
    match indices {
      Some(indices) if indices.iter().all(|index| !present[*index]) => MaybeBool::False,
      _ => MaybeBool::Unknown,
    }
  };
  filters.iter().any(|(exprs, cwd)| {
    filter_exprs_precheck(exprs, None, None, None, cwd, &mut code) != MaybeBool::False
  })
}

/// Which needles occur in the chunk's glue, module sources (comments and literal spellings) or
/// module AST atoms (renamed and generated names, decoded string values, nodes added after
/// parsing).
fn find_needles(needles: &[Vec<u8>], text: &ChunkText<'_>) -> Vec<bool> {
  let mut scan = AtomScan { needles, present: vec![false; needles.len()], missing: needles.len() };
  for glue in text.glue {
    scan.test(glue.as_bytes());
  }
  for program in text.programs {
    scan.test(program.0.source_text.as_bytes());
  }
  for program in text.programs {
    if scan.missing == 0 {
      break;
    }
    scan.visit_program(&program.0);
  }
  scan.present
}

struct AtomScan<'n> {
  needles: &'n [Vec<u8>],
  present: Vec<bool>,
  missing: usize,
}

impl AtomScan<'_> {
  fn test(&mut self, text: &[u8]) {
    if self.missing == 0 {
      return;
    }
    for (needle, present) in self.needles.iter().zip(&mut self.present) {
      if !*present && memmem::find(text, needle).is_some() {
        *present = true;
        self.missing -= 1;
      }
    }
  }
}

impl<'a> Visit<'a> for AtomScan<'_> {
  fn visit_identifier_name(&mut self, it: &IdentifierName<'a>) {
    self.test(it.name.as_bytes());
  }

  fn visit_identifier_reference(&mut self, it: &IdentifierReference<'a>) {
    self.test(it.name.as_bytes());
  }

  fn visit_binding_identifier(&mut self, it: &BindingIdentifier<'a>) {
    self.test(it.name.as_bytes());
  }

  fn visit_label_identifier(&mut self, it: &LabelIdentifier<'a>) {
    self.test(it.name.as_bytes());
  }

  fn visit_private_identifier(&mut self, it: &PrivateIdentifier<'a>) {
    self.test(it.name.as_bytes());
  }

  fn visit_string_literal(&mut self, it: &StringLiteral<'a>) {
    self.test(it.value.as_bytes());
    if let Some(raw) = &it.raw {
      self.test(raw.as_bytes());
    }
  }

  fn visit_template_element(&mut self, it: &TemplateElement<'a>) {
    self.test(it.value.raw.as_bytes());
    if let Some(cooked) = &it.value.cooked {
      self.test(cooked.as_bytes());
    }
  }

  fn visit_reg_exp_literal(&mut self, it: &RegExpLiteral<'a>) {
    self.test(it.regex.pattern.text.as_bytes());
    if let Some(raw) = &it.raw {
      self.test(raw.as_bytes());
    }
  }

  fn visit_big_int_literal(&mut self, it: &BigIntLiteral<'a>) {
    if let Some(raw) = &it.raw {
      self.test(raw.as_bytes());
    }
  }

  fn visit_jsx_identifier(&mut self, it: &JSXIdentifier<'a>) {
    self.test(it.name.as_bytes());
  }

  fn visit_jsx_text(&mut self, it: &JSXText<'a>) {
    self.test(it.value.as_bytes());
    if let Some(raw) = &it.raw {
      self.test(raw.as_bytes());
    }
  }

  fn visit_directive(&mut self, it: &Directive<'a>) {
    self.test(it.directive.as_bytes());
    self.visit_string_literal(&it.expression);
  }

  fn visit_hashbang(&mut self, it: &Hashbang<'a>) {
    self.test(it.value.as_bytes());
  }
}
