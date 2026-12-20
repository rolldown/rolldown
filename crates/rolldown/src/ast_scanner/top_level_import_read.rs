use super::StmtInfoSource;
use oxc::ast::ast::{
  ArrowFunctionExpression, AssignmentPattern, BindingIdentifier, CallExpression, ExportDeclaration,
  ExportFromDeclaration, ExportNamedDeclaration, Expression, Function, IdentifierReference,
  Program, PropertyDefinition, Statement, VariableDeclarator,
};
use oxc::ast_visit::{VisitJs, walk_js};
use oxc::semantic::{ScopeFlags, Scoping, SymbolId};

/// Local bindings that module DCE must retain for their potentially throwing reads.
/// See internal-docs/inline-const/design.md.
pub fn local_tdz_readers<'s, 'ast>(
  program: &'s Program<'ast>,
  scoping: &Scoping,
) -> Vec<&'s BindingIdentifier<'ast>> {
  let mut readers = Vec::new();
  for stmt in &program.body {
    let Statement::VariableDeclaration(decl) = stmt else { continue };
    if decl.declarations.len() < 2 || !decl.kind.is_lexical() {
      continue;
    }
    for source in StmtInfoSource::iter(stmt) {
      if let StmtInfoSource::Declarator { declarator, .. } = source
        && !TopLevelReads::detect(scoping, source, false).tdz.is_empty()
      {
        readers.extend(declarator.id.get_binding_identifiers());
      }
    }
  }
  readers
}

/// Finds binding reads that may run during module evaluation.
///
/// This is the execution-order-sensitive signal for imported-binding reads. It is a deliberate
/// **over-approximation** — sound for wrapping decisions, where the only dangerous mistake is
/// under-reporting (a genuinely order-sensitive statement reported as `false` could be unwrapped
/// and reordered across a mutation). When unsure we report `true`.
///
/// Why a dedicated uniform walk instead of threading the fact through the side-effect analyzer:
/// completeness. The side-effect analyzer propagates facts per expression form, which is how gaps
/// creep in (e.g. an imported binding buried in a mid-chain computed key such as `a[imp].y`, or a
/// namespace aliased into a local). Here we simply visit **every** sub-node once, so no expression
/// form can be missed, and any newly added syntax is covered by default.
///
/// What is skipped, and why it stays sound:
/// - **Function / arrow bodies** are skipped when the function is merely declared or stored because
///   they run at call time. Directly invoked function literals are the exception: their parameter
///   defaults run immediately, as do non-generator bodies, so `visit_call_expression` traverses
///   those parts explicitly.
/// - **Import declarations and re-export specifiers** (`export { a }`, `export { a } from '...'`)
///   forward bindings; they do not read a value. Only the `declaration` half of an export (e.g.
///   `export const x = imp`) evaluates at module-eval time.
/// - **Type annotations** are erased at runtime.
///
/// Instance field values run at construction. Count their imports conservatively for wrapping,
/// but a reference there does not make a stored class throw when it is defined.
///
/// Known limitation, inherent to any syntactic analysis: under
/// `treeshake.propertyReadSideEffects: false`, a getter/`Proxy` trap that reads an imported binding
/// is invisible here. That is the option's explicit "reads are side-effect-free" promise, not a gap
/// this walk can close.
pub struct TopLevelReads<'a> {
  scopes: &'a Scoping,
  uninitialized: std::ops::Range<u32>,
  pub reads_import: bool,
  pub tdz: Vec<SymbolId>,
}

impl<'a> TopLevelReads<'a> {
  pub fn detect(scopes: &'a Scoping, stmt: StmtInfoSource, check_imports: bool) -> Self {
    let uninitialized = match stmt {
      StmtInfoSource::Declarator { declaration, declarator, .. }
        if declaration.declarations.len() > 1 && declaration.kind.is_lexical() =>
      {
        declarator.span.start..declaration.span.end
      }
      _ => 0..0,
    };
    let mut reads = Self { scopes, uninitialized, reads_import: false, tdz: Vec::new() };
    if check_imports || !reads.uninitialized.is_empty() {
      stmt.visit(&mut reads);
    }
    reads
  }

  fn done(&self) -> bool {
    self.reads_import && self.uninitialized.is_empty()
  }

  fn visit_immediately_invoked_function(&mut self, callee: &Expression<'_>) {
    match callee.get_inner_expression() {
      Expression::FunctionExpression(function) => {
        self.visit_formal_parameters(&function.params);
        if !function.generator
          && let Some(body) = &function.body
        {
          self.visit_function_body(body);
        }
      }
      Expression::ArrowFunctionExpression(arrow) => {
        self.visit_formal_parameters(&arrow.params);
        self.visit_arrow_function_body(&arrow.body);
      }
      Expression::SequenceExpression(sequence) => {
        if let Some(last) = sequence.expressions.last() {
          self.visit_immediately_invoked_function(last);
        }
      }
      _ => {}
    }
  }
}

impl<'ast> VisitJs<'ast> for TopLevelReads<'_> {
  // Evaluate the initializer before binding the pattern, and each default before its target.
  // In `[a, b = a]`, only `a` is initialized when the default runs.
  // See internal-docs/inline-const/design.md.
  fn visit_variable_declarator(&mut self, it: &VariableDeclarator<'ast>) {
    if let Some(init) = &it.init {
      self.visit_expression(init);
    }
    self.visit_binding_pattern(&it.id);
  }

  fn visit_assignment_pattern(&mut self, it: &AssignmentPattern<'ast>) {
    self.visit_expression(&it.right);
    self.visit_binding_pattern(&it.left);
  }

  fn visit_binding_identifier(&mut self, it: &BindingIdentifier<'ast>) {
    if self.uninitialized.contains(&it.span.start)
      && self.scopes.symbol_scope_id(it.symbol_id()) == self.scopes.root_scope_id()
    {
      self.uninitialized.start = it.span.end;
    }
  }

  fn visit_identifier_reference(&mut self, it: &IdentifierReference<'ast>) {
    let Some(id) = it.reference_id.get().and_then(|id| self.scopes.get_reference(id).symbol_id())
    else {
      return;
    };
    let flags = self.scopes.symbol_flags(id);
    if flags.is_import() {
      self.reads_import = true;
    } else if !self.uninitialized.is_empty()
      && flags.is_block_scoped()
      && self.scopes.symbol_scope_id(id) == self.scopes.root_scope_id()
      && self.uninitialized.contains(&self.scopes.symbol_span(id).start)
    {
      self.tdz.push(id);
    }
  }

  fn visit_property_definition(&mut self, it: &PropertyDefinition<'ast>) {
    if it.r#static || self.uninitialized.is_empty() {
      return walk_js::walk_property_definition(self, it);
    }
    self.visit_decorators(&it.decorators);
    self.visit_property_key(&it.key);
    if let Some(value) = &it.value {
      let outer = std::mem::take(&mut self.uninitialized);
      self.visit_expression(value);
      self.uninitialized = outer;
    }
  }

  // Prune the rest of the walk once we've already found a read.
  fn visit_expression(&mut self, it: &Expression<'ast>) {
    if self.done() {
      return;
    }
    walk_js::walk_expression(self, it);
  }

  // Merely creating a function does not run its parameters or body.
  fn visit_function(&mut self, _it: &Function<'ast>, _flags: ScopeFlags) {}
  fn visit_arrow_function_expression(&mut self, _it: &ArrowFunctionExpression<'ast>) {}

  fn visit_call_expression(&mut self, it: &CallExpression<'ast>) {
    if self.done() {
      return;
    }
    walk_js::walk_call_expression(self, it);
    if !self.done() {
      self.visit_immediately_invoked_function(&it.callee);
    }
  }

  // An export declaration (`export const x = imp`) evaluates at module-eval time.
  fn visit_export_declaration(&mut self, it: &ExportDeclaration<'ast>) {
    self.visit_declaration(&it.declaration);
  }

  // `export { a }` / `export { a } from '...'` forward bindings without reading them.
  fn visit_export_named_declaration(&mut self, _it: &ExportNamedDeclaration<'ast>) {}
  fn visit_export_from_declaration(&mut self, _it: &ExportFromDeclaration<'ast>) {}
}

#[cfg(test)]
mod test {
  use super::{StmtInfoSource, TopLevelReads, local_tdz_readers};
  use oxc::span::SourceType;
  use rolldown_ecmascript::{EcmaAst, EcmaCompiler};

  /// One bool per top-level statement: does it read an imported binding at module-eval time?
  fn detect(code: &str) -> Vec<bool> {
    let source_type = SourceType::tsx();
    let mut ast = EcmaCompiler::parse("<Noop>", code, source_type).unwrap();
    let program = ast.program();
    let semantic = EcmaAst::make_semantic(program);
    let scoping = semantic.into_scoping();
    program
      .body
      .iter()
      .map(|stmt| {
        TopLevelReads::detect(&scoping, StmtInfoSource::Statement(stmt), true).reads_import
      })
      .collect()
  }

  #[test]
  fn destructuring_initialization_order() {
    let has_tdz = |code: &str| {
      let mut ast = EcmaCompiler::parse("<Noop>", code, SourceType::mjs()).unwrap();
      let program = ast.program();
      let scoping = EcmaAst::make_semantic(program).into_scoping();
      !local_tdz_readers(program, &scoping).is_empty()
    };
    assert!(!has_tdz("const [a, b = a] = [7], c = b;"));
    assert!(!has_tdz("const {a, [a]: [b = a] = []} = obj, c = b;"));
    assert!(has_tdz("const [a = a] = [], c = 0;"));
    assert!(has_tdz("const [a = b, b] = [], c = 0;"));
    assert!(has_tdz("const [[a] = [a]] = [], c = 0;"));
    assert!(has_tdz("const [a] = [a], c = 0;"));
    assert!(has_tdz("const [a, b = c] = [7], c = 0;"));
  }

  #[test]
  fn direct_and_member_reads() {
    // Import declaration itself reads nothing; the read is in `snap`.
    assert_eq!(
      detect("import { counter } from './state'; export const snap = counter;"),
      vec![false, true]
    );
    // Member chain rooted at an import.
    assert_eq!(
      detect("import { obj } from './state'; export const snap = obj.value;"),
      vec![false, true]
    );
    // Import read as a call argument at top level.
    assert_eq!(detect("import { x } from './state'; sideEffect(x);"), vec![false, true]);
    // Import read inside a compound expression.
    assert_eq!(
      detect("import { x } from './state'; export const o = { a: x };"),
      vec![false, true]
    );
  }

  #[test]
  fn nested_computed_key_hole_is_closed() {
    // `a[imp].y` — the import is a mid-chain computed key. This is exactly the gap the per-form
    // analyzer missed; the uniform walk catches it unconditionally (no `propertyReadSideEffects`
    // dependence).
    assert_eq!(
      detect("import { key } from './state'; const obj = {}; export const snap = obj[key].y;"),
      vec![false, false, true]
    );
    assert_eq!(
      detect("import { key } from './state'; const obj = {}; export const snap = obj[key][key];"),
      vec![false, false, true]
    );
  }

  #[test]
  fn namespace_member_and_alias() {
    // Namespace member read.
    assert_eq!(
      detect("import * as ns from './state'; export const snap = ns.foo;"),
      vec![false, true]
    );
    // Namespace aliased into a local, then read through the alias. Flagging the bare `ns` read on
    // the `const x = ns` statement is what makes the module order-sensitive — closing the alias
    // gap conservatively.
    assert_eq!(
      detect("import * as ns from './state'; const x = ns; export const snap = x.foo;"),
      vec![false, true, false]
    );
  }

  #[test]
  fn function_and_arrow_bodies_are_deferred() {
    // Reading an import inside a function/arrow body is a call-time read, not module-eval time.
    assert_eq!(
      detect("import { counter } from './state'; export function read() { return counter; }"),
      vec![false, false]
    );
    assert_eq!(
      detect("import { counter } from './state'; export const read = () => counter;"),
      vec![false, false]
    );
    // Class method bodies are deferred too.
    assert_eq!(
      detect("import { x } from './state'; export class C { m() { return x; } }"),
      vec![false, false]
    );
  }

  #[test]
  fn immediately_invoked_functions_run_during_module_evaluation() {
    assert_eq!(
      detect("import { value } from './state'; export const snapshot = (() => value)();"),
      vec![false, true]
    );
    assert_eq!(
      detect(
        "import { value } from './state'; export const snapshot = (function () { return value })();"
      ),
      vec![false, true]
    );
    // Parameter defaults run when the function is called.
    assert_eq!(
      detect("import { value } from './state'; export const snapshot = ((x = value) => x)();"),
      vec![false, true]
    );
    // A sequence expression calls only its final expression.
    assert_eq!(
      detect("import { value } from './state'; export const snapshot = (0, (() => value))();"),
      vec![false, true]
    );
    assert_eq!(
      detect(
        "import { value } from './state'; export const snapshot = ((() => value), (() => 0))();"
      ),
      vec![false, false]
    );
  }

  #[test]
  fn immediately_invoked_generator_only_runs_parameter_initializers() {
    assert_eq!(
      detect(
        "import { value } from './state'; export const iterator = (function* (x = value) {})();"
      ),
      vec![false, true]
    );
    assert_eq!(
      detect(
        "import { value } from './state'; export const iterator = (function* () { yield value })();"
      ),
      vec![false, false]
    );
  }

  #[test]
  fn reexports_and_non_imports_are_not_reads() {
    // Pure re-export barrel forwards a binding without reading its value.
    assert_eq!(detect("export { a } from './a';"), vec![false]);
    assert_eq!(detect("import { a } from './a'; export { a };"), vec![false, false]);
    // A local (non-import) binding read is not order-sensitive here.
    assert_eq!(detect("const a = 1; export const b = a;"), vec![false, false]);
  }

  #[test]
  fn default_export_value_is_a_read() {
    assert_eq!(detect("import { a } from './a'; export default a;"), vec![false, true]);
  }

  #[test]
  fn instance_field_initializers_are_conservatively_flagged() {
    assert_eq!(detect("import { x } from './state'; export class C { f = x; }"), vec![false, true]);
  }

  #[test]
  fn class_definition_time_reads_are_flagged() {
    // Static field initializers run at class-definition (module-eval) time.
    assert_eq!(
      detect("import { x } from './state'; export class C { static s = x; }"),
      vec![false, true]
    );
    // A superclass expression is evaluated at class-definition time.
    assert_eq!(
      detect("import { Base } from './state'; export class C extends Base {}"),
      vec![false, true]
    );
  }
}
