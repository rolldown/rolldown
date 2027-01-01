//! Syntactic helpers of the analysis: the reference collector for excluded code, and checks that
//! only look at the AST.

use oxc::{
  ast::{
    AstKind,
    ast::{
      Argument, ArrowFunctionExpression, BindingPattern, CallExpression, Class, ClassElement,
      DoWhileStatement, Expression, ForInStatement, ForOfStatement, ForStatement, FormalParameters,
      Function, FunctionBody, IdentifierReference, IfStatement, LabeledStatement, ObjectExpression,
      ObjectMethodKind, ObjectPropertyKind, Program, PropertyKey, Statement, SwitchCase,
      TryStatement, VariableDeclarationKind, WhileStatement,
    },
  },
  ast_visit::{VisitJs, walk_js},
  semantic::{NodeId, ReferenceId, ScopeFlags, ScopeId, Scoping, SymbolFlags, SymbolId},
};
use oxc_str::CompactStr;
use rolldown_common::{AstScopes, ImportRecordIdx};
use rustc_hash::{FxHashMap, FxHashSet};

use super::{
  builtins::{DESCRIPTOR_FIELDS, DefineTarget},
  value::{Lit, is_proto_setter, literal_key, static_key_name},
};

/// A part of an included statement that the output does not contain.
#[derive(Clone, Copy)]
pub enum Excluded<'a> {
  Stmt(&'a Statement<'a>),
  Expr(&'a Expression<'a>),
  Prop(&'a ObjectPropertyKind<'a>),
  Arg(&'a Argument<'a>),
}

/// The references in a piece of code.
#[derive(Default)]
pub struct Refs {
  /// How many identifier references resolve to each symbol.
  pub symbols: FxHashMap<SymbolId, u32>,
  /// Node ids of the member expressions.
  pub members: FxHashSet<NodeId>,
  /// Node ids that `module.imports` maps to an import record.
  pub imports: FxHashSet<NodeId>,
}

pub struct RefCollector<'r> {
  pub scopes: &'r AstScopes,
  pub imports: &'r FxHashMap<NodeId, ImportRecordIdx>,
  /// The object identifiers of the statement's `MemberExpr` entries. They are not `Symbol`
  /// entries, so they do not count.
  pub member_roots: &'r FxHashSet<ReferenceId>,
  pub refs: Refs,
}

impl RefCollector<'_> {
  pub fn collect(&mut self, part: Excluded) {
    match part {
      Excluded::Stmt(stmt) => self.visit_statement(stmt),
      Excluded::Expr(expr) => self.visit_expression(expr),
      Excluded::Prop(prop) => self.visit_object_property_kind(prop),
      Excluded::Arg(arg) => self.visit_argument(arg),
    }
  }
}

impl<'v> VisitJs<'v> for RefCollector<'_> {
  fn enter_node(&mut self, kind: AstKind<'v>) {
    match kind {
      AstKind::IdentifierReference(ident) => {
        if let Some(ref_id) = ident.reference_id.get()
          && !self.member_roots.contains(&ref_id)
          && let Some(symbol_id) = self.scopes.symbol_id_for(ref_id)
        {
          *self.refs.symbols.entry(symbol_id).or_default() += 1;
        }
      }
      AstKind::StaticMemberExpression(_) | AstKind::ComputedMemberExpression(_) => {
        self.refs.members.insert(kind.node_id());
      }
      _ => {}
    }
    if !self.imports.is_empty() {
      let node_id = kind.node_id();
      if self.imports.contains_key(&node_id) {
        self.refs.imports.insert(node_id);
      }
    }
  }
}

/// Finds a node kind in code that runs in the current function, so it skips nested functions
/// (arrow functions too, unless `into_arrows`). In a class it skips everything, unless
/// `into_classes`: then it visits all parts of the class except the methods. The `extends`
/// clause and the computed keys run in the current function, and the other parts only make the
/// search find more.
struct Finder<F> {
  matches: F,
  into_arrows: bool,
  into_classes: bool,
  found: bool,
}

impl<'v, F: FnMut(&AstKind<'v>) -> bool> VisitJs<'v> for Finder<F> {
  fn enter_node(&mut self, kind: AstKind<'v>) {
    if !self.found && (self.matches)(&kind) {
      self.found = true;
    }
  }

  fn visit_function(&mut self, _it: &Function<'v>, _flags: ScopeFlags) {}

  fn visit_arrow_function_expression(&mut self, it: &oxc::ast::ast::ArrowFunctionExpression<'v>) {
    if self.into_arrows {
      walk_js::walk_arrow_function_expression(self, it);
    }
  }

  fn visit_class(&mut self, it: &Class<'v>) {
    if self.into_classes {
      walk_js::walk_class(self, it);
    }
  }
}

/// Whether the body of `func` reads `this` or `super`. Arrow functions inside see the same
/// values.
pub fn function_uses_this(func: &Function) -> bool {
  let mut finder = this_finder();
  walk_function_parts(&mut finder, func);
  finder.found
}

/// Whether the body of `func` reads its `arguments` object.
pub fn function_uses_arguments(func: &Function) -> bool {
  let mut finder = Finder {
    matches: |kind: &AstKind| matches!(kind, AstKind::IdentifierReference(ident) if ident.name == "arguments"),
    into_arrows: true,
    into_classes: true,
    found: false,
  };
  walk_function_parts(&mut finder, func);
  finder.found
}

fn walk_function_parts<'v, V: VisitJs<'v>>(visitor: &mut V, func: &Function<'v>) {
  visitor.visit_formal_parameters(&func.params);
  if let Some(body) = &func.body {
    visitor.visit_function_body(body);
  }
}

fn this_finder() -> Finder<impl FnMut(&AstKind) -> bool> {
  Finder {
    matches: |kind: &AstKind| matches!(kind, AstKind::ThisExpression(_) | AstKind::Super(_)),
    into_arrows: true,
    into_classes: true,
    found: false,
  }
}

/// Whether code of the class can reach the class object in a way that the analysis does not
/// track: a static element reads `this` or `super`, an `accessor` property exists, or a class
/// expression refers to its own name. The name of a class declaration is a binding of the
/// module or of a function, so the walk sees each reference to it.
pub fn class_opaque(class: &Class) -> bool {
  let static_this = class.body.body.iter().any(|element| match element {
    ClassElement::MethodDefinition(method) => method.r#static && function_uses_this(&method.value),
    ClassElement::PropertyDefinition(prop) => {
      prop.r#static
        && prop.value.as_ref().is_some_and(|value| {
          let mut finder = this_finder();
          finder.visit_expression(value);
          finder.found
        })
    }
    ClassElement::StaticBlock(block) => {
      let mut finder = this_finder();
      finder.visit_statements(&block.body);
      finder.found
    }
    ClassElement::AccessorProperty(_) => true,
    ClassElement::TSIndexSignature(_) => false,
  });
  static_this
    || (class.is_expression()
      && class.id.as_ref().is_some_and(|id| {
        let mut finder = NameFinder { name: id.name.as_str(), found: false };
        finder.visit_class(class);
        finder.found
      }))
}

/// Finds a reference to a name anywhere, nested functions included.
struct NameFinder<'n> {
  name: &'n str,
  found: bool,
}

impl<'v> VisitJs<'v> for NameFinder<'_> {
  fn enter_node(&mut self, kind: AstKind<'v>) {
    if let AstKind::IdentifierReference(ident) = kind
      && ident.name == self.name
    {
      self.found = true;
    }
  }
}

/// Whether a method of the object literal reads `this` or `super`.
pub fn object_uses_this(obj: &ObjectExpression) -> bool {
  obj.properties.iter().any(|prop| match prop {
    ObjectPropertyKind::ObjectProperty(prop) => {
      matches!(&prop.value, Expression::FunctionExpression(func) if function_uses_this(func))
    }
    ObjectPropertyKind::MethodProperty(prop) => function_uses_this(&prop.value),
    ObjectPropertyKind::SpreadProperty(_) => false,
  })
}

/// The arguments of the `return` statements of the current function.
pub fn return_arguments<'a>(stmts: &'a [Statement<'a>], out: &mut Vec<&'a Expression<'a>>) {
  for stmt in stmts {
    return_arguments_in(stmt, out);
  }
}

fn return_arguments_in<'a>(stmt: &'a Statement<'a>, out: &mut Vec<&'a Expression<'a>>) {
  match stmt {
    Statement::ReturnStatement(ret) => out.extend(ret.argument.as_ref()),
    Statement::BlockStatement(block) => return_arguments(&block.body, out),
    Statement::IfStatement(if_stmt) => {
      return_arguments_in(&if_stmt.consequent, out);
      if let Some(alternate) = &if_stmt.alternate {
        return_arguments_in(alternate, out);
      }
    }
    Statement::ForStatement(for_stmt) => return_arguments_in(&for_stmt.body, out),
    Statement::ForInStatement(for_in) => return_arguments_in(&for_in.body, out),
    Statement::ForOfStatement(for_of) => return_arguments_in(&for_of.body, out),
    Statement::WhileStatement(while_stmt) => return_arguments_in(&while_stmt.body, out),
    Statement::DoWhileStatement(do_while) => return_arguments_in(&do_while.body, out),
    Statement::SwitchStatement(switch) => {
      for case in &switch.cases {
        return_arguments(&case.consequent, out);
      }
    }
    Statement::TryStatement(try_stmt) => {
      return_arguments(&try_stmt.block.body, out);
      if let Some(handler) = &try_stmt.handler {
        return_arguments(&handler.body.body, out);
      }
      if let Some(finalizer) = &try_stmt.finalizer {
        return_arguments(&finalizer.body, out);
      }
    }
    Statement::LabeledStatement(labeled) => return_arguments_in(&labeled.body, out),
    Statement::WithStatement(with) => return_arguments_in(&with.body, out),
    _ => {}
  }
}

/// Whether `stmt` contains a `return` of the current function.
pub fn contains_return(stmt: &Statement) -> bool {
  let mut finder = Finder {
    matches: |kind: &AstKind| matches!(kind, AstKind::ReturnStatement(_)),
    into_arrows: false,
    into_classes: false,
    found: false,
  };
  finder.visit_statement(stmt);
  finder.found
}

/// Whether removing `stmt` would remove a `var`, or a sloppy-mode function declaration (Annex
/// B.3.2.1 hoists it to a `var` binding too; see `var_bindings`).
pub fn contains_var_decl(stmt: &Statement) -> bool {
  let (vars, fns) = var_bindings(stmt, false);
  !vars.is_empty() || !fns.is_empty()
}

/// `var` bindings declared in `stmt`, and separately the plain (non-`async`, non-generator)
/// function declarations in it, each paired with the scope its params and body introduce.
/// Both lists are in source order, deduped, and skip nested functions and classes. A function
/// declaration that is itself the unbraced body of an `if`/`for`/`while`/`do...while`/label is
/// left out of `fns`: Annex B.3.3 wraps it in an implicit block first, which the caller's scope
/// walk doesn't model (see `is_hoistable_fn_decl`). `in_body_position` is that same concern for
/// `stmt` itself: pass `true` when the caller took it as an `if`'s consequent/alternate
/// (`walk_if`'s `dead`), `false` for a statement-list item.
pub fn var_bindings(
  stmt: &Statement,
  in_body_position: bool,
) -> (Vec<SymbolId>, Vec<(SymbolId, Option<ScopeId>)>) {
  let mut collector = VarBindings::default();
  if in_body_position {
    collector.visit_body(stmt);
  } else {
    collector.visit_statement(stmt);
  }
  (collector.vars, collector.fns)
}

#[derive(Default)]
struct VarBindings {
  vars: Vec<SymbolId>,
  fns: Vec<(SymbolId, Option<ScopeId>)>,
}

impl VarBindings {
  /// A single-statement position (`if` consequent/alternate, loop body, label body): skip a
  /// bare function declaration there (Annex B.3.3's implicit-block case), visit anything else
  /// normally.
  fn visit_body<'v>(&mut self, stmt: &Statement<'v>) {
    if matches!(stmt, Statement::FunctionDeclaration(_)) {
      return;
    }
    self.visit_statement(stmt);
  }
}

impl<'v> VisitJs<'v> for VarBindings {
  // Same as the default `walk_js::walk_*` for each, just routing the single-statement body
  // through `visit_body` instead of `visit_statement`.

  fn visit_if_statement(&mut self, it: &IfStatement<'v>) {
    self.visit_expression(&it.test);
    self.visit_body(&it.consequent);
    if let Some(alternate) = &it.alternate {
      self.visit_body(alternate);
    }
  }

  fn visit_for_statement(&mut self, it: &ForStatement<'v>) {
    if let Some(init) = &it.init {
      self.visit_for_statement_init(init);
    }
    if let Some(test) = &it.test {
      self.visit_expression(test);
    }
    if let Some(update) = &it.update {
      self.visit_expression(update);
    }
    self.visit_body(&it.body);
  }

  fn visit_for_in_statement(&mut self, it: &ForInStatement<'v>) {
    self.visit_for_statement_left(&it.left);
    self.visit_expression(&it.right);
    self.visit_body(&it.body);
  }

  fn visit_for_of_statement(&mut self, it: &ForOfStatement<'v>) {
    self.visit_for_statement_left(&it.left);
    self.visit_expression(&it.right);
    self.visit_body(&it.body);
  }

  fn visit_while_statement(&mut self, it: &WhileStatement<'v>) {
    self.visit_expression(&it.test);
    self.visit_body(&it.body);
  }

  fn visit_do_while_statement(&mut self, it: &DoWhileStatement<'v>) {
    self.visit_body(&it.body);
    self.visit_expression(&it.test);
  }

  fn visit_labeled_statement(&mut self, it: &LabeledStatement<'v>) {
    self.visit_body(&it.body);
  }

  fn visit_function(&mut self, it: &Function<'v>, _flags: ScopeFlags) {
    if it.is_declaration()
      && !it.r#async
      && !it.generator
      && let Some(id) = &it.id
      && let Some(symbol_id) = id.symbol_id.get()
      && !self.fns.iter().any(|&(existing, _)| existing == symbol_id)
    {
      self.fns.push((symbol_id, it.scope_id.get()));
    }
  }

  fn visit_arrow_function_expression(&mut self, _it: &ArrowFunctionExpression<'v>) {}

  fn visit_class(&mut self, _it: &Class<'v>) {}

  fn enter_node(&mut self, kind: AstKind<'v>) {
    if let AstKind::VariableDeclaration(decl) = kind
      && decl.kind == VariableDeclarationKind::Var
    {
      for declarator in &decl.declarations {
        for id in declarator.id.get_binding_identifiers() {
          if let Some(symbol_id) = id.symbol_id.get()
            && !self.vars.contains(&symbol_id)
          {
            self.vars.push(symbol_id);
          }
        }
      }
    }
  }
}

/// Whether `try_stmt` can discard a throw of its block: it has a `catch` clause, or its `finally`
/// block has a `return`, a `break`, or a `continue`. Its block is a catching `try` block. The code
/// that runs after such a block sees whether the block throws, also when code that oxc treats as
/// pure throws. See internal-docs/advanced-tree-shaking/design.md.
pub fn discards_throw(try_stmt: &TryStatement) -> bool {
  try_stmt.handler.is_some()
    || try_stmt.finalizer.as_ref().is_some_and(|finalizer| {
      let mut finder = Finder {
        matches: |kind: &AstKind| {
          matches!(
            kind,
            AstKind::ReturnStatement(_)
              | AstKind::BreakStatement(_)
              | AstKind::ContinueStatement(_)
          )
        },
        into_arrows: false,
        into_classes: false,
        found: false,
      };
      finder.visit_block_statement(finalizer);
      finder.found
    })
}

/// The parameters of a function whose arguments a catching `try` block (see [`discards_throw`])
/// in the function can call. Such a block reads the parameter, or the `arguments` object of the
/// function. The check compares names, so another binding with the same name only makes the walk
/// keep more code. See internal-docs/advanced-tree-shaking/design.md.
#[derive(Debug, Default)]
pub struct CaughtParams {
  /// The positions of the parameters. The position of the rest parameter is the number of the
  /// other parameters.
  positions: Vec<usize>,
  /// Such a block reads `arguments`, which gives each argument.
  all: bool,
}

impl CaughtParams {
  /// Whether such a block can call the argument at `index`. `None` is an argument at an unknown
  /// position, after a spread argument.
  pub fn contains(&self, params: &FormalParameters, index: Option<usize>) -> bool {
    if self.all {
      return true;
    }
    match index {
      None => !self.positions.is_empty(),
      Some(index) if index < params.items.len() => self.positions.contains(&index),
      Some(_) => params.rest.is_some() && self.positions.contains(&params.items.len()),
    }
  }
}

/// The parameters of a function whose arguments a catching `try` block in the function can call.
/// Nested functions count, because the block can call them. `has_arguments` is for a function that
/// has its own `arguments` object.
pub fn caught_params(
  params: &FormalParameters,
  body: &[Statement],
  has_arguments: bool,
) -> CaughtParams {
  struct CaughtParamFinder<'n> {
    names: &'n [(&'n str, usize)],
    has_arguments: bool,
    /// The number of catching `try` blocks around the visit.
    caught: u32,
    found: CaughtParams,
  }

  impl<'v> VisitJs<'v> for CaughtParamFinder<'_> {
    fn enter_node(&mut self, kind: AstKind<'v>) {
      let AstKind::IdentifierReference(ident) = kind else {
        return;
      };
      if self.caught == 0 {
        return;
      }
      if self.has_arguments && ident.name == "arguments" {
        self.found.all = true;
      }
      for &(name, position) in self.names {
        if ident.name == name && !self.found.positions.contains(&position) {
          self.found.positions.push(position);
        }
      }
    }

    fn visit_try_statement(&mut self, it: &TryStatement<'v>) {
      let caught = u32::from(discards_throw(it));
      self.caught += caught;
      self.visit_block_statement(&it.block);
      self.caught -= caught;
      if let Some(handler) = &it.handler {
        self.visit_catch_clause(handler);
      }
      if let Some(finalizer) = &it.finalizer {
        self.visit_block_statement(finalizer);
      }
    }
  }

  let mut names = Vec::new();
  for (position, item) in params.items.iter().enumerate() {
    for id in item.pattern.get_binding_identifiers() {
      names.push((id.name.as_str(), position));
    }
  }
  if let Some(rest) = &params.rest {
    for id in rest.rest.argument.get_binding_identifiers() {
      names.push((id.name.as_str(), params.items.len()));
    }
  }
  let mut finder =
    CaughtParamFinder { names: &names, has_arguments, caught: 0, found: CaughtParams::default() };
  finder.visit_formal_parameters(params);
  for stmt in body {
    finder.visit_statement(stmt);
  }
  finder.found
}

/// Whether `new` of the class puts elements on the new object: instance fields, `accessor`
/// properties, or private methods.
pub fn installs_instance_elements(class: &Class) -> bool {
  class.body.body.iter().any(|element| match element {
    ClassElement::PropertyDefinition(prop) => !prop.r#static,
    ClassElement::AccessorProperty(prop) => !prop.r#static,
    ClassElement::MethodDefinition(method) => {
      !method.r#static && method.key.is_private_identifier()
    }
    ClassElement::StaticBlock(_) | ClassElement::TSIndexSignature(_) => false,
  })
}

/// The functions of a module that are methods, getters, setters, or constructors of an object
/// literal or a class. `new` of such a function throws.
pub fn method_functions(program: &Program) -> FxHashSet<NodeId> {
  struct Methods(FxHashSet<NodeId>);

  impl<'v> VisitJs<'v> for Methods {
    fn enter_node(&mut self, kind: AstKind<'v>) {
      match kind {
        AstKind::ObjectMethodProperty(prop) => {
          self.0.insert(prop.value.node_id());
        }
        AstKind::MethodDefinition(method) => {
          self.0.insert(method.value.node_id());
        }
        _ => {}
      }
    }
  }

  let mut methods = Methods(FxHashSet::default());
  methods.visit_program(program);
  methods.0
}

/// The `Object.defineProperty(o, key, descriptor)` and `Object.defineProperties(o, descriptors)`
/// calls that cannot throw when they pass the checks of `define_property_effects`, on an object
/// that no other code can see. `o` is a `let` or `const` binding of an object or array literal.
/// Each call is an expression statement after the declaration in the same statement list, so it
/// runs at most one time for each object, after the literal created the object. Every reference
/// to `o` is the target of such a call or of a later `Object.freeze(o)` statement. The keys are
/// literals, and no key is a key of `DefineTarget::is_restricted`. So the object is extensible at
/// each definition, and each key is new, a configurable property, or a property that an earlier
/// call defined. A definition of such a property is valid when the property is configurable, or
/// when each field of the descriptor has the same primitive literal value in the descriptor of
/// the last definition. A direct `eval` can also read `o`, so the caller checks for it. See
/// internal-docs/advanced-tree-shaking/design.md.
pub fn held_definitions(program: &Program, scopes: &AstScopes) -> FxHashSet<NodeId> {
  struct Definitions<'s> {
    scopes: &'s AstScopes,
    calls: FxHashSet<NodeId>,
  }

  /// A call of `Object.defineProperty`, `Object.defineProperties`, or `Object.freeze`: the
  /// index of its statement in the list, the method, and the call.
  type Use<'s, 'v> = (usize, &'static str, &'s CallExpression<'v>);

  impl Definitions<'_> {
    /// Adds the definitions of `uses` when the statement at `decl_idx` declares the binding
    /// `symbol_id` with the literal `init`, and `uses` are all the references to the binding.
    fn add(&mut self, symbol_id: SymbolId, decl_idx: usize, init: &Expression, uses: &[Use]) {
      let (target, literal) = match init {
        Expression::ObjectExpression(obj) => (DefineTarget::Object, Some(&**obj)),
        Expression::ArrayExpression(_) => (DefineTarget::Array, None),
        _ => return,
      };
      let mut defined: FxHashMap<CompactStr, Defined> = FxHashMap::default();
      // The keys of `literal`, made one time, at the first key that no earlier call defined.
      let mut literal_keys = None;
      let mut calls = Vec::new();
      let mut frozen = false;
      for &(idx, method, call) in uses {
        // A use before the declaration reads the binding in its temporal dead zone.
        if idx <= decl_idx {
          return;
        }
        let arg = |index: usize| call.arguments.get(index).and_then(Argument::as_expression);
        let definitions = match method {
          "freeze" => {
            frozen = true;
            continue;
          }
          // A definition on a frozen object throws.
          _ if frozen => return,
          "defineProperty" => arg(1).and_then(literal_key).map(|key| vec![(key, arg(2))]),
          _ => arg(1).and_then(map_definitions),
        };
        let Some(definitions) = definitions else {
          return;
        };
        for (key, descriptor) in definitions {
          if target.is_restricted(&key) {
            return;
          }
          let fields = descriptor.and_then(|descriptor| descriptor_fields(descriptor, self.scopes));
          let configurable = match defined.get(&key) {
            Some(previous) => {
              if !previous.configurable && !is_same_definition(fields.as_ref(), previous) {
                return;
              }
              previous.configurable
            }
            // The literal can create the property, which is configurable.
            None => literal
              .is_some_and(|obj| literal_keys.get_or_insert_with(|| own_keys(obj)).contains(&key)),
          };
          // A definition that leaves out `configurable` keeps it, and a new property is not
          // configurable then.
          let configurable = match &fields {
            Some(fields) => match fields.get("configurable") {
              Some(value) => value.as_ref().is_some_and(Lit::truthy),
              None => configurable,
            },
            None => false,
          };
          defined.insert(key, Defined { fields, configurable });
        }
        calls.push(call.node_id());
      }
      if uses.len() == self.scopes.get_resolved_references(symbol_id).count() {
        self.calls.extend(calls);
      }
    }

    /// The binding and the method when `call` calls `defineProperty`, `defineProperties`, or
    /// `freeze` of the global `Object` with a binding as the first argument.
    fn method_target(&self, call: &CallExpression) -> Option<(SymbolId, &'static str)> {
      if call.optional || call.arguments.iter().any(|arg| matches!(arg, Argument::SpreadElement(_)))
      {
        return None;
      }
      let member = call.callee.without_parentheses().as_member_expression()?;
      let Expression::Identifier(object) = member.object().without_parentheses() else {
        return None;
      };
      if object.name != "Object"
        || !object.reference_id.get().is_some_and(|id| self.scopes.is_unresolved(id))
      {
        return None;
      }
      let method = match member.static_property_name()?.as_str()? {
        "defineProperty" => "defineProperty",
        "defineProperties" => "defineProperties",
        "freeze" => "freeze",
        _ => return None,
      };
      let Expression::Identifier(target) =
        call.arguments.first()?.as_expression()?.without_parentheses()
      else {
        return None;
      };
      let symbol_id = target.reference_id.get().and_then(|id| self.scopes.symbol_id_for(id))?;
      Some((symbol_id, method))
    }
  }

  impl<'v> VisitJs<'v> for Definitions<'_> {
    fn visit_statements(&mut self, stmts: &oxc::allocator::Vec<'v, Statement<'v>>) {
      // The calls on each binding, in the order of the statements.
      let mut uses: FxHashMap<SymbolId, Vec<Use>> = FxHashMap::default();
      for (idx, stmt) in stmts.iter().enumerate() {
        if let Statement::ExpressionStatement(stmt) = stmt
          && let Expression::CallExpression(call) = stmt.expression.without_parentheses()
          && let Some((symbol_id, method)) = self.method_target(call)
        {
          uses.entry(symbol_id).or_default().push((idx, method, call));
        }
      }
      if !uses.is_empty() {
        for (idx, stmt) in stmts.iter().enumerate() {
          let Statement::VariableDeclaration(decl) = stmt else {
            continue;
          };
          if !matches!(decl.kind, VariableDeclarationKind::Let | VariableDeclarationKind::Const) {
            continue;
          }
          for declarator in &decl.declarations {
            if let BindingPattern::BindingIdentifier(id) = &declarator.id
              && let Some(symbol_id) = id.symbol_id.get()
              && let Some(init) = &declarator.init
              && let Some(uses) = uses.get(&symbol_id)
            {
              self.add(symbol_id, idx, init.without_parentheses(), uses);
            }
          }
        }
      }
      walk_js::walk_statements(self, stmts);
    }
  }

  let mut definitions = Definitions { scopes, calls: FxHashSet::default() };
  definitions.visit_program(program);
  definitions.calls
}

/// The fields of a descriptor, with the value of each field when it is a primitive literal.
type Fields = FxHashMap<&'static str, Option<Lit>>;

/// A property that an earlier call defined.
struct Defined {
  /// The fields of the descriptor of the last definition, when the walk knows each of them.
  fields: Option<Fields>,
  configurable: bool,
}

/// The key of a property of an object literal, when it is not computed or is a literal.
fn literal_prop_key(prop: &ObjectPropertyKind) -> Option<CompactStr> {
  let key = prop.key()?;
  match key.as_expression() {
    Some(expr) => literal_key(expr),
    None => static_key_name(key),
  }
}

/// The keys and the descriptors that `Object.defineProperties` reads from an object literal,
/// when each key is a literal. Only the last value of a key that repeats is a descriptor, so
/// such a key makes the map unknown.
fn map_definitions<'s, 'v>(
  map: &'s Expression<'v>,
) -> Option<Vec<(CompactStr, Option<&'s Expression<'v>>)>> {
  let Expression::ObjectExpression(map) = map.without_parentheses() else {
    return None;
  };
  let mut definitions: Vec<(CompactStr, Option<&Expression>)> = Vec::new();
  for prop in &map.properties {
    let data = prop.as_property()?;
    // `__proto__: value` sets the prototype, which `Object.defineProperties` does not read.
    if is_proto_setter(prop) {
      continue;
    }
    let key = literal_prop_key(prop)?;
    definitions.push((key, Some(&data.value)));
  }
  // A set, not a scan of the earlier keys, keeps a large map linear.
  let mut keys = FxHashSet::default();
  definitions.iter().all(|(key, _)| keys.insert(key)).then_some(definitions)
}

/// The fields of a descriptor object literal. `None` when the walk does not know each field:
/// a spread, a computed key that is not a literal, a getter or a setter at a field, or a
/// prototype that is not `null` or `Object.prototype`. The last definition of a field wins.
fn descriptor_fields(descriptor: &Expression, scopes: &AstScopes) -> Option<Fields> {
  let Expression::ObjectExpression(obj) = descriptor.without_parentheses() else {
    return None;
  };
  let mut fields = Fields::default();
  for prop in &obj.properties {
    if is_proto_setter(prop) {
      if matches!(prop.as_property()?.value.without_parentheses(), Expression::NullLiteral(_)) {
        continue;
      }
      return None;
    }
    let key = literal_prop_key(prop)?;
    let Some(field) = DESCRIPTOR_FIELDS.iter().find(|field| **field == key) else {
      continue;
    };
    let value = match prop {
      ObjectPropertyKind::ObjectProperty(data) => primitive_literal(&data.value, scopes),
      ObjectPropertyKind::MethodProperty(method) if method.kind == ObjectMethodKind::Method => None,
      _ => return None,
    };
    fields.insert(field, value);
  }
  Some(fields)
}

/// The value of a primitive literal or of the global `undefined`.
fn primitive_literal(expr: &Expression, scopes: &AstScopes) -> Option<Lit> {
  match expr.without_parentheses() {
    Expression::StringLiteral(lit) => lit.value.as_str().map(|value| Lit::Str(value.into())),
    Expression::NumericLiteral(lit) => Some(Lit::Number(lit.value)),
    Expression::BooleanLiteral(lit) => Some(Lit::Bool(lit.value)),
    Expression::NullLiteral(_) => Some(Lit::Null),
    Expression::Identifier(ident)
      if ident.name == "undefined"
        && ident.reference_id.get().is_some_and(|id| scopes.is_unresolved(id)) =>
    {
      Some(Lit::Undefined)
    }
    _ => None,
  }
}

/// Whether each field of the new descriptor has the same primitive literal value in the
/// descriptor of the last definition. Then the definition changes nothing, so it cannot throw.
fn is_same_definition(fields: Option<&Fields>, previous: &Defined) -> bool {
  let (Some(fields), Some(previous)) = (fields, previous.fields.as_ref()) else {
    return false;
  };
  fields.iter().all(|(field, value)| {
    matches!((value, previous.get(field)), (Some(value), Some(Some(other))) if value.same(other))
  })
}

/// The keys of the own properties that the object literal creates, when the walk knows the key.
/// A spread or a computed key that is not a literal can create more properties.
fn own_keys(obj: &ObjectExpression) -> FxHashSet<CompactStr> {
  obj.properties.iter().filter(|prop| !is_proto_setter(prop)).filter_map(literal_prop_key).collect()
}

/// Whether evaluating `init` runs no code. It only reads bindings and creates literals,
/// functions, objects, and classes. Then a function in `init` runs only through the value of
/// `init`, so a binding that holds the value holds the function. `is_primitive_ref` tells whether
/// a reference reads a binding whose value is a primitive. See
/// internal-docs/advanced-tree-shaking/design.md.
pub fn creates_only(
  init: &Expression,
  is_primitive_ref: &impl Fn(&IdentifierReference) -> bool,
) -> bool {
  match init.without_parentheses() {
    Expression::ArrowFunctionExpression(_)
    | Expression::FunctionExpression(_)
    | Expression::Identifier(_) => true,
    Expression::ObjectExpression(obj) => obj.properties.iter().all(|prop| match prop {
      ObjectPropertyKind::ObjectProperty(prop) => {
        is_plain_key(&prop.key, is_primitive_ref) && creates_only(&prop.value, is_primitive_ref)
      }
      ObjectPropertyKind::MethodProperty(prop) => is_plain_key(&prop.key, is_primitive_ref),
      // A spread runs getters.
      ObjectPropertyKind::SpreadProperty(_) => false,
    }),
    Expression::ClassExpression(class) => class_creates_only(class, is_primitive_ref),
    expr => expr.is_literal(),
  }
}

/// Static keys, literal computed keys and keys that read a primitive binding convert without running code.
fn is_plain_key(
  key: &PropertyKey,
  is_primitive_ref: &impl Fn(&IdentifierReference) -> bool,
) -> bool {
  match key.as_expression() {
    Some(Expression::Identifier(ident)) => is_primitive_ref(ident),
    key => key.is_none_or(Expression::is_literal),
  }
}

/// Whether the definition of `class` runs no code: no decorator, no static block, a static
/// field value that `creates_only`, and computed keys that convert with no code (`is_plain_key`).
/// The code of an instance field runs only in `new`, which reads the class.
pub fn class_creates_only(
  class: &Class,
  is_primitive_ref: &impl Fn(&IdentifierReference) -> bool,
) -> bool {
  let plain_key = |key: &PropertyKey| is_plain_key(key, is_primitive_ref);
  let creates = |value: &Expression| creates_only(value, is_primitive_ref);
  class.decorators.is_empty()
    && class.heritage_expression().is_none_or(creates)
    && class.body.body.iter().all(|element| match element {
      ClassElement::StaticBlock(_) => false,
      ClassElement::MethodDefinition(method) => {
        method.decorators.is_empty() && plain_key(&method.key)
      }
      ClassElement::PropertyDefinition(prop) => {
        prop.decorators.is_empty()
          && plain_key(&prop.key)
          && (!prop.r#static || prop.value.as_ref().is_none_or(creates))
      }
      ClassElement::AccessorProperty(prop) => {
        prop.decorators.is_empty()
          && plain_key(&prop.key)
          && (!prop.r#static || prop.value.as_ref().is_none_or(creates))
      }
      ClassElement::TSIndexSignature(_) => true,
    })
}

/// Records each outermost function of the code that it visits as held by `holder`.
struct HeldFns<'h> {
  holder: SymbolId,
  held: &'h mut FxHashMap<ScopeId, SymbolId>,
}

impl<'v> VisitJs<'v> for HeldFns<'_> {
  fn visit_function(&mut self, func: &Function<'v>, _flags: ScopeFlags) {
    if let Some(scope_id) = func.scope_id.get() {
      self.held.insert(scope_id, self.holder);
    }
  }

  fn visit_arrow_function_expression(&mut self, arrow: &ArrowFunctionExpression<'v>) {
    if let Some(scope_id) = arrow.scope_id.get() {
      self.held.insert(scope_id, self.holder);
    }
  }
}

/// Facts about the local `let`, `const`, and `var` bindings of one top-level statement. They
/// decide whether a read of such a binding can run before the initialization: in the temporal
/// dead zone, or before a `var` gets its value. See
/// internal-docs/advanced-tree-shaking/implementation.md.
#[derive(Default)]
pub struct LocalTdz {
  /// The end of each class declaration, of the declarator of each `let` or `const` with an
  /// initializer, and of each `var` with an initializer directly in a function body and no other
  /// declaration. Such a `var` runs one time in each run of the function. A declaration in a
  /// `case` clause is not here: a jump to a later clause skips it.
  decl_end: FxHashMap<SymbolId, u32>,
  /// The start of each reference to a local variable, function declaration, or class.
  ref_start: FxHashMap<ReferenceId, u32>,
  /// The start of each function, keyed by its scope, with the binding of a function
  /// declaration. A function declaration exists from the start of the scope that contains it.
  fn_scopes: FxHashMap<ScopeId, (u32, Option<SymbolId>)>,
  /// The `let`, `const`, or class binding that holds each function, keyed by its scope. The
  /// declaration of the binding runs no code (see `creates_only`), so the function runs only
  /// through a reference to the binding.
  held: FxHashMap<ScopeId, SymbolId>,
}

impl LocalTdz {
  pub fn collect(stmt: &Statement, scoping: &Scoping) -> Self {
    let mut collector = LocalTdzCollector { scoping, tdz: Self::default(), case_decls: Vec::new() };
    collector.visit_statement(stmt);
    let LocalTdzCollector { mut tdz, case_decls, .. } = collector;
    for symbol_id in case_decls {
      tdz.decl_end.remove(&symbol_id);
    }
    tdz
  }

  /// Whether the reference `ref_id` to the local binding `symbol_id` runs only after the
  /// initialization of the binding.
  pub fn is_read_safe(&self, scoping: &Scoping, symbol_id: SymbolId, ref_id: ReferenceId) -> bool {
    let (Some(&end), Some(&start)) = (self.decl_end.get(&symbol_id), self.ref_start.get(&ref_id))
    else {
      return false;
    };
    let decl_scope = scoping.symbol_scope_id(symbol_id);
    let scope = scoping.get_reference(ref_id).scope_id();
    self.runs_after(scoping, decl_scope, end, start, scope, &mut FxHashSet::default())
  }

  /// Whether code at `start` in `scope`, a scope inside `decl_scope`, runs only after the
  /// position `end` in the same run of `decl_scope`. In one run of a scope, the statements run
  /// in source order, apart from the jumps of a `switch`. A function runs only after its
  /// creation, and a function that a binding holds runs only through a reference to the binding.
  /// `checked` holds the bindings of functions whose check is in progress or passed.
  fn runs_after(
    &self,
    scoping: &Scoping,
    decl_scope: ScopeId,
    end: u32,
    start: u32,
    scope: ScopeId,
    checked: &mut FxHashSet<SymbolId>,
  ) -> bool {
    // The outermost function between the code and the declaration.
    let mut outermost = None;
    let mut current = scope;
    while current != decl_scope {
      let flags = scoping.scope_flags(current);
      if flags.is_with() {
        return false;
      }
      if flags.intersects(ScopeFlags::Function | ScopeFlags::Arrow | ScopeFlags::ClassStaticBlock) {
        outermost = Some(current);
      }
      let Some(parent) = scoping.scope_parent_id(current) else {
        return false;
      };
      current = parent;
    }
    let Some(func_scope) = outermost else {
      return start >= end;
    };
    let Some(&(func_start, declared)) = self.fn_scopes.get(&func_scope) else {
      return false;
    };
    let binding = match declared {
      Some(binding) => binding,
      None if func_start >= end => return true,
      None => match self.held.get(&func_scope) {
        Some(&holder) => holder,
        None => return false,
      },
    };
    // The function can run early only through a reference to `binding` that runs early. A
    // reference in the function itself, or in another function of the binding, runs only after
    // a first call from outside.
    if !checked.insert(binding) {
      return true;
    }
    scoping.get_resolved_reference_ids(binding).iter().all(|&ref_id| {
      let ref_scope = scoping.get_reference(ref_id).scope_id();
      is_scope_inside(scoping, ref_scope, func_scope)
        || self.ref_start.get(&ref_id).is_some_and(|&ref_start| {
          self.runs_after(scoping, decl_scope, end, ref_start, ref_scope, checked)
        })
    })
  }
}

fn is_scope_inside(scoping: &Scoping, mut scope: ScopeId, ancestor: ScopeId) -> bool {
  loop {
    if scope == ancestor {
      return true;
    }
    match scoping.scope_parent_id(scope) {
      Some(parent) => scope = parent,
      None => return false,
    }
  }
}

struct LocalTdzCollector<'s> {
  scoping: &'s Scoping,
  tdz: LocalTdz,
  /// The bindings that a declaration directly in a `case` clause declares.
  case_decls: Vec<SymbolId>,
}

impl<'v> VisitJs<'v> for LocalTdzCollector<'_> {
  fn enter_node(&mut self, kind: AstKind<'v>) {
    match kind {
      AstKind::VariableDeclaration(decl)
        if matches!(decl.kind, VariableDeclarationKind::Let | VariableDeclarationKind::Const) =>
      {
        for declarator in &decl.declarations {
          let Some(init) = &declarator.init else {
            continue;
          };
          for id in declarator.id.get_binding_identifiers() {
            if let Some(symbol_id) = id.symbol_id.get() {
              self.tdz.decl_end.insert(symbol_id, declarator.span.end);
            }
          }
          if let BindingPattern::BindingIdentifier(id) = &declarator.id
            && let Some(holder) = id.symbol_id.get()
            && creates_only(init, &|_| false)
          {
            HeldFns { holder, held: &mut self.tdz.held }.visit_expression(init);
          }
        }
      }
      AstKind::Class(class) if class.is_declaration() => {
        if let Some(holder) = class.id.as_ref().and_then(|id| id.symbol_id.get()) {
          self.tdz.decl_end.insert(holder, class.span.end);
          // A local key binding stays unknown here, so only a literal key converts with no code.
          if class_creates_only(class, &|_| false) {
            HeldFns { holder, held: &mut self.tdz.held }.visit_class(class);
          }
        }
      }
      AstKind::IdentifierReference(ident) => {
        if let Some(ref_id) = ident.reference_id.get()
          && let Some(symbol_id) = self.scoping.get_reference(ref_id).symbol_id()
          && self.scoping.symbol_scope_id(symbol_id) != self.scoping.root_scope_id()
          && self
            .scoping
            .symbol_flags(symbol_id)
            .intersects(SymbolFlags::Variable | SymbolFlags::Function | SymbolFlags::Class)
        {
          self.tdz.ref_start.insert(ref_id, ident.span.start);
        }
      }
      AstKind::Function(func) => {
        if let Some(scope_id) = func.scope_id.get() {
          let declared = if func.is_function_declaration() {
            func.id.as_ref().and_then(|id| id.symbol_id.get())
          } else {
            None
          };
          self.tdz.fn_scopes.insert(scope_id, (func.span.start, declared));
        }
      }
      AstKind::ArrowFunctionExpression(arrow) => {
        if let Some(scope_id) = arrow.scope_id.get() {
          self.tdz.fn_scopes.insert(scope_id, (arrow.span.start, None));
        }
      }
      AstKind::StaticBlock(block) => {
        if let Some(scope_id) = block.scope_id.get() {
          self.tdz.fn_scopes.insert(scope_id, (block.span.start, None));
        }
      }
      _ => {}
    }
  }

  fn visit_function_body(&mut self, body: &FunctionBody<'v>) {
    for stmt in &body.statements {
      if let Statement::VariableDeclaration(decl) = stmt
        && decl.kind == VariableDeclarationKind::Var
      {
        for declarator in decl.declarations.iter().filter(|declarator| declarator.init.is_some()) {
          for id in declarator.id.get_binding_identifiers() {
            // Another declaration of the binding can write it again.
            if let Some(symbol_id) = id.symbol_id.get()
              && self.scoping.symbol_redeclarations(symbol_id).is_empty()
            {
              self.tdz.decl_end.insert(symbol_id, declarator.span.end);
            }
          }
        }
      }
    }
    walk_js::walk_function_body(self, body);
  }

  fn visit_switch_case(&mut self, case: &SwitchCase<'v>) {
    for stmt in &case.consequent {
      match stmt {
        Statement::VariableDeclaration(decl) => self.case_decls.extend(
          decl
            .declarations
            .iter()
            .flat_map(|declarator| declarator.id.get_binding_identifiers())
            .filter_map(|id| id.symbol_id.get()),
        ),
        Statement::ClassDeclaration(class) => {
          self.case_decls.extend(class.id.as_ref().and_then(|id| id.symbol_id.get()));
        }
        _ => {}
      }
    }
    walk_js::walk_switch_case(self, case);
  }
}
