use oxc::{
  ast::ast::{
    Argument, ArrayExpression, ArrayExpressionElement, ArrowFunctionExpression, BinaryExpression,
    BinaryOperator, BindingPattern, BindingProperty, CallExpression, ChainElement, Class,
    ConditionalExpression, Expression, FormalParameters, Function, IdentifierReference,
    LogicalExpression, LogicalOperator, MemberExpression, ObjectExpression, ObjectMethodKind,
    ObjectMethodProperty, ObjectProperty, ObjectPropertyKind, PropertyKey, RegExpFlags,
    RegExpLiteral, Statement, UnaryExpression, UnaryOperator,
  },
  semantic::{NodeId, ReferenceId, ScopeId, SymbolId},
};
use oxc_str::CompactStr;
use rolldown_common::{ModuleIdx, StmtInfoIdx, SymbolRef, WrapKind};

use super::{
  Analyzer,
  collect::{self, LocalTdz},
  env::{DeclKind, Init, Site},
  facts::{
    ArgJoin, CallArgs, CallRecord, ElementValues, LocalKey, NodeKey, ParamInfo, ParamReads, Summary,
  },
};

/// Keys of a function whose reads can lead to calls that the analysis does not see.
const CALL_KEYS: [&str; 5] = ["apply", "arguments", "bind", "call", "caller"];

/// A deeper evaluation gives up and returns `Value::Unknown`.
pub const MAX_DEPTH: u32 = 64;
/// An evaluation with retries defers a summary that it reaches at this depth. See
/// `Analyzer::with_retry`.
pub const DEFER_DEPTH: u32 = MAX_DEPTH - 16;
/// The number of summaries that one outermost evaluation can compute from depth 0.
const WARM_BUDGET: u32 = 64;

#[derive(Debug, Clone)]
pub enum Lit {
  Undefined,
  Null,
  Bool(bool),
  Number(f64),
  Str(CompactStr),
}

impl Lit {
  pub fn truthy(&self) -> bool {
    match self {
      Lit::Undefined | Lit::Null => false,
      Lit::Bool(value) => *value,
      Lit::Number(value) => *value != 0.0 && !value.is_nan(),
      Lit::Str(value) => !value.is_empty(),
    }
  }

  /// The same value, in the sense of `Object.is`.
  pub fn same(&self, other: &Lit) -> bool {
    match (self, other) {
      (Lit::Number(a), Lit::Number(b)) => a.to_bits() == b.to_bits() || (a.is_nan() && b.is_nan()),
      _ => self.strict_eq(other),
    }
  }

  fn strict_eq(&self, other: &Lit) -> bool {
    match (self, other) {
      (Lit::Undefined, Lit::Undefined) | (Lit::Null, Lit::Null) => true,
      (Lit::Bool(a), Lit::Bool(b)) => a == b,
      (Lit::Number(a), Lit::Number(b)) => a == b,
      (Lit::Str(a), Lit::Str(b)) => a == b,
      _ => false,
    }
  }

  fn loose_eq(&self, other: &Lit) -> Option<bool> {
    match (self, other) {
      (Lit::Undefined | Lit::Null, Lit::Undefined | Lit::Null) => Some(true),
      (Lit::Undefined | Lit::Null, _) | (_, Lit::Undefined | Lit::Null) => Some(false),
      (Lit::Bool(_), Lit::Bool(_))
      | (Lit::Number(_), Lit::Number(_))
      | (Lit::Str(_), Lit::Str(_)) => Some(self.strict_eq(other)),
      _ => None,
    }
  }

  fn type_of(&self) -> &'static str {
    match self {
      Lit::Undefined => "undefined",
      Lit::Null => "object",
      Lit::Bool(_) => "boolean",
      Lit::Number(_) => "number",
      Lit::Str(_) => "string",
    }
  }

  pub fn to_number(&self) -> Option<f64> {
    match self {
      Lit::Undefined => Some(f64::NAN),
      Lit::Null => Some(0.0),
      Lit::Bool(value) => Some(f64::from(u8::from(*value))),
      Lit::Number(value) => Some(*value),
      Lit::Str(_) => None,
    }
  }
}

#[derive(Debug, Clone, Copy)]
pub enum FnNode<'a> {
  Function(&'a Function<'a>),
  Arrow(&'a ArrowFunctionExpression<'a>),
}

impl<'a> FnNode<'a> {
  pub fn node_id(self) -> NodeId {
    match self {
      FnNode::Function(func) => func.node_id(),
      FnNode::Arrow(arrow) => arrow.node_id(),
    }
  }

  pub fn params(self) -> &'a FormalParameters<'a> {
    match self {
      FnNode::Function(func) => &func.params,
      FnNode::Arrow(arrow) => &arrow.params,
    }
  }

  pub fn scope_id(self) -> Option<ScopeId> {
    match self {
      FnNode::Function(func) => func.scope_id.get(),
      FnNode::Arrow(arrow) => arrow.scope_id.get(),
    }
  }

  pub fn is_async(self) -> bool {
    match self {
      FnNode::Function(func) => func.r#async,
      FnNode::Arrow(arrow) => arrow.r#async,
    }
  }

  pub fn is_generator(self) -> bool {
    matches!(self, FnNode::Function(func) if func.generator)
  }

  /// Whether a `/*#__NO_SIDE_EFFECTS__*/` comment marks the function.
  pub fn is_no_side_effects(self) -> bool {
    match self {
      FnNode::Function(func) => func.pure,
      FnNode::Arrow(arrow) => arrow.pure,
    }
  }

  /// The body of a concise arrow function.
  pub fn expression_body(self) -> Option<&'a Expression<'a>> {
    match self {
      FnNode::Function(_) => None,
      FnNode::Arrow(arrow) => arrow.get_expression(),
    }
  }

  pub fn body_statements(self) -> &'a [Statement<'a>] {
    match self {
      FnNode::Function(func) => func.body.as_ref().map_or(&[], |body| body.statements.as_slice()),
      FnNode::Arrow(arrow) => {
        arrow.get_function_body().map_or(&[], |body| body.statements.as_slice())
      }
    }
  }
}

/// An object literal. All objects that one literal creates share one entity, so the facts about
/// the entity hold for each of them.
#[derive(Debug, Clone, Copy)]
pub struct ObjValue<'a> {
  /// Where the literal runs, which is also where its property values run.
  pub site: Site,
  pub node: &'a ObjectExpression<'a>,
  /// The canonical top-level binding whose initializer contains the literal, directly or below a
  /// property path. Such a literal runs one time. `None` for a literal in another position, which
  /// can run more than one time, so its objects have no single identity.
  pub holder: Option<SymbolRef>,
}

impl ObjValue<'_> {
  pub fn key(&self) -> (ModuleIdx, NodeId) {
    (self.site.module, self.node.node_id())
  }
}

/// An array literal. Like an object literal, all arrays that one literal creates share one
/// entity. A write to an array can change its length, so any write makes every element unknown.
#[derive(Debug, Clone, Copy)]
pub struct ArrValue<'a> {
  pub site: Site,
  pub node: &'a ArrayExpression<'a>,
  pub holder: Option<SymbolRef>,
}

impl ArrValue<'_> {
  pub fn key(&self) -> (ModuleIdx, NodeId) {
    (self.site.module, self.node.node_id())
  }
}

/// The index that a property key names, if the key is an array index.
pub fn array_index(key: &str) -> Option<usize> {
  let index = key.parse::<u32>().ok().filter(|index| *index != u32::MAX)?;
  (index.to_string() == key).then_some(index as usize)
}

#[derive(Debug, Clone, Copy)]
pub struct FnValue<'a> {
  pub module: ModuleIdx,
  /// The top-level statement that contains the function.
  pub stmt: StmtInfoIdx,
  pub node: FnNode<'a>,
  /// The canonical binding that holds the function. `None` when the function comes from an
  /// expression that can run more than one time.
  pub holder: Option<SymbolRef>,
}

impl FnValue<'_> {
  pub fn key(&self) -> (ModuleIdx, NodeId) {
    (self.module, self.node.node_id())
  }

  pub fn body_site(&self) -> Site {
    Site { module: self.module, stmt: self.stmt, in_function: true }
  }
}

/// A class. Like an object literal, all classes that one class node creates share one entity.
/// See internal-docs/advanced-tree-shaking/implementation.md.
#[derive(Debug, Clone, Copy)]
pub struct ClassValue<'a> {
  /// Where the class definition runs, which is also where its static fields run.
  pub site: Site,
  pub node: &'a Class<'a>,
  /// The canonical top-level binding that holds the class. `None` for a class from an
  /// expression that can run more than one time.
  pub holder: Option<SymbolRef>,
}

impl ClassValue<'_> {
  pub fn key(&self) -> (ModuleIdx, NodeId) {
    (self.site.module, self.node.node_id())
  }
}

/// A regular expression literal. Like an object literal, all objects that one literal creates
/// share one entity.
#[derive(Debug, Clone, Copy)]
pub struct RegExpValue<'a> {
  pub site: Site,
  pub node: &'a RegExpLiteral<'a>,
  pub holder: Option<SymbolRef>,
}

impl RegExpValue<'_> {
  pub fn key(&self) -> (ModuleIdx, NodeId) {
    (self.site.module, self.node.node_id())
  }

  /// Whether `exec` and `test` write `lastIndex`.
  pub fn writes_last_index(&self) -> bool {
    self.node.regex.flags.intersects(RegExpFlags::G | RegExpFlags::Y)
  }

  pub fn is_global(&self) -> bool {
    self.node.regex.flags.contains(RegExpFlags::G)
  }
}

/// What the analysis knows about the truth value of a value that it does not know. `a && 0` is
/// always falsy, but its value can be `0`, `''`, `0n`, or `document.all`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Truth {
  Any,
  Truthy,
  Falsy,
}

impl Truth {
  fn of(truthy: Option<bool>) -> Self {
    match truthy {
      None => Truth::Any,
      Some(true) => Truth::Truthy,
      Some(false) => Truth::Falsy,
    }
  }

  fn known(self) -> Option<bool> {
    match self {
      Truth::Any => None,
      Truth::Truthy => Some(true),
      Truth::Falsy => Some(false),
    }
  }
}

#[derive(Debug, Clone)]
pub enum Value<'a> {
  Unknown(Truth),
  Lit(Lit),
  /// A primitive whose value the analysis does not know: `undefined`, `null`, a boolean, a
  /// number, or a string. It is never a symbol or a BigInt, so converting it to a number, a
  /// string, or a property key runs no user code and cannot throw.
  Prim(Truth),
  Object(ObjValue<'a>),
  Array(ArrValue<'a>),
  RegExp(RegExpValue<'a>),
  Function(FnValue<'a>),
  Class(ClassValue<'a>),
  /// The namespace object of an analyzed ES module.
  Namespace(ModuleIdx),
  /// A symbol from a call of the global `Symbol` or of `Symbol.for`. Each evaluation of
  /// `Symbol()` gives a new symbol, so the analysis knows only that the value is a symbol.
  Symbol,
}

/// Whether converting `value` to a property key runs no user code.
pub fn is_primitive_key(value: &Value) -> bool {
  matches!(value, Value::Lit(_) | Value::Prim(_) | Value::Symbol)
}

impl Value<'_> {
  pub const UNKNOWN: Self = Value::Unknown(Truth::Any);
  pub const PRIM: Self = Value::Prim(Truth::Any);

  pub fn truthy(&self) -> Option<bool> {
    match self {
      Value::Unknown(truth) | Value::Prim(truth) => truth.known(),
      Value::Lit(lit) => Some(lit.truthy()),
      Value::Object(_)
      | Value::Array(_)
      | Value::RegExp(_)
      | Value::Function(_)
      | Value::Class(_)
      | Value::Namespace(_)
      | Value::Symbol => Some(true),
    }
  }

  pub fn nullish(&self) -> Option<bool> {
    match self {
      Value::Lit(lit) => Some(matches!(lit, Lit::Undefined | Lit::Null)),
      // `null` and `undefined` are falsy, so a truthy value is not nullish.
      Value::Unknown(Truth::Truthy)
      | Value::Prim(Truth::Truthy)
      | Value::Object(_)
      | Value::Array(_)
      | Value::RegExp(_)
      | Value::Function(_)
      | Value::Class(_)
      | Value::Namespace(_)
      | Value::Symbol => Some(false),
      Value::Unknown(_) | Value::Prim(_) => None,
    }
  }

  /// Whether the value is a primitive that converts to a number or a string without user code
  /// and without an error.
  pub fn is_primitive(&self) -> bool {
    matches!(self, Value::Lit(_) | Value::Prim(_))
  }

  /// Whether the value can be `undefined`, which a default value replaces.
  pub fn may_be_undefined(&self) -> bool {
    match self {
      Value::Lit(lit) => matches!(lit, Lit::Undefined),
      Value::Unknown(truth) | Value::Prim(truth) => *truth != Truth::Truthy,
      Value::Object(_)
      | Value::Array(_)
      | Value::RegExp(_)
      | Value::Function(_)
      | Value::Class(_)
      | Value::Namespace(_)
      | Value::Symbol => false,
    }
  }

  fn same(&self, other: &Value) -> bool {
    match (self, other) {
      (Value::Lit(a), Value::Lit(b)) => a.same(b),
      (Value::Object(a), Value::Object(b)) => {
        a.key() == b.key() && a.holder.is_some() && a.holder == b.holder
      }
      (Value::Array(a), Value::Array(b)) => {
        a.key() == b.key() && a.holder.is_some() && a.holder == b.holder
      }
      (Value::RegExp(a), Value::RegExp(b)) => {
        a.key() == b.key() && a.holder.is_some() && a.holder == b.holder
      }
      (Value::Function(a), Value::Function(b)) => {
        a.key() == b.key() && a.holder.is_some() && a.holder == b.holder
      }
      (Value::Class(a), Value::Class(b)) => {
        a.key() == b.key() && a.holder.is_some() && a.holder == b.holder
      }
      (Value::Namespace(a), Value::Namespace(b)) => a == b,
      _ => false,
    }
  }
}

fn strict_equals(left: &Value, right: &Value) -> Option<bool> {
  match (left, right) {
    (Value::Lit(a), Value::Lit(b)) => Some(a.strict_eq(b)),
    (
      Value::Lit(_) | Value::Prim(_),
      Value::Object(_)
      | Value::Array(_)
      | Value::RegExp(_)
      | Value::Function(_)
      | Value::Class(_)
      | Value::Namespace(_),
    )
    | (
      Value::Object(_)
      | Value::Array(_)
      | Value::RegExp(_)
      | Value::Function(_)
      | Value::Class(_)
      | Value::Namespace(_),
      Value::Lit(_) | Value::Prim(_),
    ) => Some(false),
    (Value::Object(a), Value::Object(b)) if a.holder.is_some() && b.holder.is_some() => {
      Some(a.key() == b.key())
    }
    (Value::Array(a), Value::Array(b)) if a.holder.is_some() && b.holder.is_some() => {
      Some(a.key() == b.key())
    }
    (Value::RegExp(a), Value::RegExp(b)) if a.holder.is_some() && b.holder.is_some() => {
      Some(a.key() == b.key())
    }
    (Value::Namespace(a), Value::Namespace(b)) => Some(a == b),
    _ => None,
  }
}

/// Merge `value` into the join `acc` of the values that one place can hold. Objects and functions
/// from one node with different holders join to that node without a holder. Different
/// primitives join to `Value::Prim`. A join keeps a truth value that all its values share.
pub fn join_value<'a>(acc: &mut Option<Value<'a>>, value: Value<'a>) {
  let Some(prev) = acc else {
    *acc = Some(value);
    return;
  };
  if prev.same(&value) {
    return;
  }
  let truth = if prev.truthy() == value.truthy() { Truth::of(value.truthy()) } else { Truth::Any };
  *acc = Some(match (&*prev, value) {
    (Value::Lit(_) | Value::Prim(_), Value::Lit(_) | Value::Prim(_)) => Value::Prim(truth),
    (Value::Object(a), Value::Object(b)) if a.key() == b.key() => {
      Value::Object(ObjValue { holder: None, ..b })
    }
    (Value::Array(a), Value::Array(b)) if a.key() == b.key() => {
      Value::Array(ArrValue { holder: None, ..b })
    }
    (Value::RegExp(a), Value::RegExp(b)) if a.key() == b.key() => {
      Value::RegExp(RegExpValue { holder: None, ..b })
    }
    (Value::Function(a), Value::Function(b)) if a.key() == b.key() => {
      Value::Function(FnValue { holder: None, ..b })
    }
    (Value::Class(a), Value::Class(b)) if a.key() == b.key() => {
      Value::Class(ClassValue { holder: None, ..b })
    }
    _ => Value::Unknown(truth),
  });
}

/// Where a binding is inside a destructuring pattern.
pub enum PatternPath {
  NotFound,
  /// The keys from the root of the pattern to the binding.
  Keys(Vec<CompactStr>),
  /// The path goes through a part that the analysis does not model: an array pattern, a computed
  /// key, a default value, or a rest element.
  Unknown,
}

/// The path of `symbol_id` in `pattern`.
pub fn pattern_path(pattern: &BindingPattern, symbol_id: SymbolId) -> PatternPath {
  match pattern {
    BindingPattern::BindingIdentifier(id) => {
      if id.symbol_id.get() == Some(symbol_id) {
        PatternPath::Keys(Vec::new())
      } else {
        PatternPath::NotFound
      }
    }
    BindingPattern::ObjectPattern(obj) => {
      for prop in &obj.properties {
        match pattern_path(&prop.value, symbol_id) {
          PatternPath::NotFound => {}
          PatternPath::Keys(mut keys) => {
            return match static_binding_key(prop) {
              Some(key) => {
                keys.insert(0, key);
                PatternPath::Keys(keys)
              }
              None => PatternPath::Unknown,
            };
          }
          PatternPath::Unknown => return PatternPath::Unknown,
        }
      }
      match &obj.rest {
        Some(rest) if !matches!(pattern_path(&rest.argument, symbol_id), PatternPath::NotFound) => {
          PatternPath::Unknown
        }
        _ => PatternPath::NotFound,
      }
    }
    BindingPattern::ArrayPattern(arr) => {
      let found = arr
        .elements
        .iter()
        .filter_map(|element| element.as_binding_pattern())
        .chain(arr.rest.as_ref().map(|rest| &rest.argument))
        .any(|element| !matches!(pattern_path(element, symbol_id), PatternPath::NotFound));
      if found { PatternPath::Unknown } else { PatternPath::NotFound }
    }
    BindingPattern::AssignmentPattern(assign) => match pattern_path(&assign.left, symbol_id) {
      PatternPath::NotFound => PatternPath::NotFound,
      _ => PatternPath::Unknown,
    },
  }
}

/// The key of a property of an object pattern, when it is not computed.
pub fn static_binding_key(prop: &BindingProperty) -> Option<CompactStr> {
  if prop.key.is_computed() {
    return None;
  }
  static_key_name(&prop.key)
}

/// The name of a property key that is not computed.
pub fn static_key_name(key: &PropertyKey) -> Option<CompactStr> {
  match key {
    // `static_name` formats a number with Rust's rules, which differ from JavaScript's for
    // exponents (`1e21` is `1e+21`), and gives a BigInt in its source form.
    PropertyKey::StaticNumericLiteral(lit) => number_key(lit.value),
    PropertyKey::StaticBigIntLiteral(_) => None,
    key => key.static_name().and_then(|name| name.as_str().map(CompactStr::new)),
  }
}

/// The property key of a string or number literal.
pub fn literal_key(expr: &Expression) -> Option<CompactStr> {
  match expr.without_parentheses() {
    Expression::StringLiteral(lit) => lit.value.as_str().map(CompactStr::new),
    Expression::NumericLiteral(lit) => number_key(lit.value),
    _ => None,
  }
}

/// The property key that a primitive literal converts to.
fn lit_key(value: Value) -> Option<CompactStr> {
  match value {
    Value::Lit(Lit::Str(value)) => Some(value),
    Value::Lit(Lit::Number(value)) => number_key(value),
    Value::Lit(Lit::Bool(value)) => Some(CompactStr::new(if value { "true" } else { "false" })),
    Value::Lit(Lit::Null) => Some(CompactStr::new("null")),
    Value::Lit(Lit::Undefined) => Some(CompactStr::new("undefined")),
    _ => None,
  }
}

/// The property key that a number converts to, for numbers that print the same in Rust and in
/// JavaScript.
#[expect(clippy::cast_possible_truncation)]
fn number_key(value: f64) -> Option<CompactStr> {
  (value.fract() == 0.0 && value.abs() < 1e15).then(|| CompactStr::new(&(value as i64).to_string()))
}

/// `__proto__: value` in an object literal sets the prototype. It is not an own property.
pub fn is_proto_setter(prop: &ObjectPropertyKind) -> bool {
  prop.as_property().is_some_and(|prop| {
    !prop.key.is_computed() && !prop.shorthand && prop.key.is_specific_static_name("__proto__")
  })
}

pub fn has_proto_setter(obj: &ObjectExpression) -> bool {
  obj.properties.iter().any(is_proto_setter)
}

/// The own property of an object literal at one key.
pub enum Slot<'a> {
  Data(&'a ObjectProperty<'a>),
  Method(&'a ObjectMethodProperty<'a>),
  Accessor {
    get: Option<&'a ObjectMethodProperty<'a>>,
    set: Option<&'a ObjectMethodProperty<'a>>,
  },
  /// The literal does not define the key, so a read finds the prototype.
  Missing,
  /// A spread or a computed key that the analysis does not know can define the key.
  Unknown,
}

/// The prototype of an object literal.
pub enum Proto<'a> {
  /// `Object.prototype`. Its only accessor is `__proto__`, which runs no user code.
  Default,
  Null,
  Object(ObjValue<'a>),
  Unknown,
}

/// The function of a method, getter or setter. The analysis models its calls only when
/// no method of the literal reads `this`.
pub fn method_fn<'a>(obj: &ObjValue<'a>, prop: &'a ObjectMethodProperty<'a>) -> FnValue<'a> {
  FnValue {
    module: obj.site.module,
    stmt: obj.site.stmt,
    node: FnNode::Function(&prop.value),
    holder: obj.holder,
  }
}

/// The initializer whose value a read of a binding gets. See `Analyzer::ident_init`.
pub struct IdentInit<'a> {
  pub init: &'a Expression<'a>,
  /// The pattern of the declaration, when the binding is inside a destructuring pattern.
  pub pattern: Option<&'a BindingPattern<'a>>,
  pub symbol_id: SymbolId,
  /// Where the initializer runs.
  pub site: Site,
}

/// How an identifier resolves in an analyzed module.
pub enum Resolved {
  /// An unresolved reference, which reads a global.
  Global,
  /// A binding in the root scope of the module.
  Root(SymbolId),
  /// A binding in an inner scope.
  Local(SymbolId),
  None,
}

#[derive(PartialEq, Eq)]
enum Flow {
  Normal,
  Abrupt,
}

impl<'a> Analyzer<'_, 'a> {
  pub fn resolve(&self, module: ModuleIdx, ident: &IdentifierReference) -> Resolved {
    let Some(facts) = self.env.module(module) else {
      return Resolved::None;
    };
    let Some(ref_id) = ident.reference_id.get() else {
      return Resolved::None;
    };
    match facts.scopes.symbol_id_for(ref_id) {
      Some(symbol_id) => {
        if self.env.symbols.is_declared_in_root_scope((module, symbol_id).into()) {
          Resolved::Root(symbol_id)
        } else {
          Resolved::Local(symbol_id)
        }
      }
      None if facts.scopes.is_unresolved(ref_id) => Resolved::Global,
      None => Resolved::None,
    }
  }

  pub fn value(&mut self, expr: &'a Expression<'a>, site: Site) -> Value<'a> {
    if self.state.depth == 0 && !self.state.retrying {
      return self.with_retry(|an| an.value(expr, site));
    }
    if self.state.depth >= MAX_DEPTH {
      return Value::UNKNOWN;
    }
    self.state.depth += 1;
    let value = self.value_inner(expr, site);
    self.state.depth -= 1;
    value
  }

  /// Run an outermost evaluation. The evaluation defers each summary (a return value or the
  /// effects of a call) that it reaches at `DEFER_DEPTH`: it uses a pessimistic result for it,
  /// and no cache keeps a result that depends on it. Then each deferred summary is computed
  /// from depth 0 into the cache, and the evaluation runs again. So the analysis follows a long
  /// chain of calls in parts, and the recursion stays below `MAX_DEPTH`.
  /// See internal-docs/advanced-tree-shaking/implementation.md.
  pub fn with_retry<T>(&mut self, eval: impl Fn(&mut Self) -> T) -> T {
    self.state.retrying = true;
    let mut budget = WARM_BUDGET;
    let result = loop {
      self.state.cut = false;
      let result = eval(self);
      if !self.state.cut || budget == 0 {
        break result;
      }
      budget -= 1;
      for summary in std::mem::take(&mut self.state.deferred) {
        self.warm(summary, &mut budget);
      }
    };
    self.state.deferred.clear();
    self.state.cut = false;
    self.state.retrying = false;
    result
  }

  /// Compute a deferred summary from depth 0, so that the cache keeps it. The summaries that the
  /// computation defers are computed first.
  fn warm(&mut self, summary: Summary<'a>, budget: &mut u32) {
    if self.is_summary_cached(summary) || !self.state.warming.insert(summary.key()) {
      return;
    }
    while *budget > 0 {
      *budget -= 1;
      self.state.cut = false;
      match summary {
        Summary::Return(func) => {
          self.return_value(func);
        }
        Summary::Invoke(func, this, construct) => {
          self.invoke_effects(func, this, construct);
        }
      }
      if !self.state.cut {
        break;
      }
      for inner in std::mem::take(&mut self.state.deferred) {
        self.warm(inner, budget);
      }
    }
    self.state.warming.remove(&summary.key());
  }

  fn is_summary_cached(&self, summary: Summary<'a>) -> bool {
    match summary {
      Summary::Return(func) => self.state.return_values.contains_key(&func.key()),
      Summary::Invoke(func, _, false) => self.state.call_effects.contains_key(&(func.key(), None)),
      Summary::Invoke(func, this, true) => {
        self.state.construct_effects.contains_key(&(func.key(), this.ctor_key()))
      }
    }
  }

  /// Defer a summary that the evaluation reached too deep. The summary of a computation in
  /// progress is part of a cycle, and then the pessimistic result is final.
  pub fn defer_summary(&mut self, summary: Summary<'a>) {
    if !self.state.warming.contains(&summary.key()) {
      self.state.deferred.push(summary);
      self.state.cut = true;
    }
  }

  fn value_inner(&mut self, expr: &'a Expression<'a>, site: Site) -> Value<'a> {
    match expr {
      Expression::BooleanLiteral(lit) => Value::Lit(Lit::Bool(lit.value)),
      Expression::NullLiteral(_) => Value::Lit(Lit::Null),
      Expression::NumericLiteral(lit) => Value::Lit(Lit::Number(lit.value)),
      Expression::StringLiteral(lit) => {
        lit.value.as_str().map_or(Value::UNKNOWN, |value| Value::Lit(Lit::Str(value.into())))
      }
      Expression::TemplateLiteral(template) => template
        .single_quasi()
        .and_then(|quasi| quasi.as_str().map(CompactStr::new))
        // Each substitution converts to a string or throws, so the result is a string.
        .map_or(Value::PRIM, |value| Value::Lit(Lit::Str(value))),
      Expression::Identifier(ident) => self.ident_value(ident, site),
      Expression::ParenthesizedExpression(paren) => self.value(&paren.expression, site),
      Expression::SequenceExpression(seq) => {
        seq.expressions.last().map_or(Value::UNKNOWN, |last| self.value(last, site))
      }
      Expression::FunctionExpression(func) => Value::Function(FnValue {
        module: site.module,
        stmt: site.stmt,
        node: FnNode::Function(func),
        holder: None,
      }),
      Expression::ArrowFunctionExpression(arrow) => Value::Function(FnValue {
        module: site.module,
        stmt: site.stmt,
        node: FnNode::Arrow(arrow),
        holder: None,
      }),
      Expression::ObjectExpression(obj) => {
        Value::Object(ObjValue { site, node: obj, holder: None })
      }
      Expression::ArrayExpression(arr) => Value::Array(ArrValue { site, node: arr, holder: None }),
      Expression::RegExpLiteral(re) => Value::RegExp(RegExpValue { site, node: re, holder: None }),
      Expression::ClassExpression(class) => {
        Value::Class(ClassValue { site, node: class, holder: None })
      }
      Expression::UnaryExpression(unary) => self.unary_value(unary, site),
      Expression::BinaryExpression(binary) => self.binary_value(binary, site),
      Expression::LogicalExpression(logical) => self.logical_value(logical, site),
      Expression::ConditionalExpression(cond) => self.conditional_value(cond, site),
      Expression::CallExpression(call) => self.call_value(call, site),
      Expression::ChainExpression(chain) => match &chain.expression {
        ChainElement::CallExpression(call) => self.call_value(call, site),
        ChainElement::TSNonNullExpression(inner) => self.value(&inner.expression, site),
        element => self.member_expr_value(element.to_member_expression(), site),
      },
      oxc::ast::match_member_expression!(Expression) => {
        self.member_expr_value(expr.to_member_expression(), site)
      }
      _ => Value::UNKNOWN,
    }
  }

  fn member_expr_value(&mut self, member: &'a MemberExpression<'a>, site: Site) -> Value<'a> {
    let object = self.value(member.object(), site);
    // A nullish object ends the whole chain, which the parts of the chain cannot express.
    if member.optional() && object.nullish() != Some(false) {
      return Value::UNKNOWN;
    }
    let key = self.member_key(member, site);
    self.member_value(object, key.as_deref(), site)
  }

  /// The value of a call. A known function is never nullish, so an optional call of it runs.
  fn call_value(&mut self, call: &'a CallExpression<'a>, site: Site) -> Value<'a> {
    if self.is_global_symbol_call(call, site.module) {
      return Value::Symbol;
    }
    match self.value(&call.callee, site) {
      Value::Function(func) => {
        self.record_call(&func, call, site);
        self.return_value(func)
      }
      _ => Value::UNKNOWN,
    }
  }

  /// Whether `call` calls the global `Symbol` or `Symbol.for`. Both give a symbol.
  pub fn is_global_symbol_call(&self, call: &CallExpression<'a>, module: ModuleIdx) -> bool {
    let callee = match call.callee.without_parentheses() {
      Expression::StaticMemberExpression(member) if member.property.name == "for" => {
        member.object.without_parentheses()
      }
      callee => callee,
    };
    matches!(
      callee,
      Expression::Identifier(ident)
        if ident.name == "Symbol" && matches!(self.resolve(module, ident), Resolved::Global)
    )
  }

  /// The value of an initializer of a top-level binding (`holder`), or of a property value of an
  /// object literal. An object literal or a function directly in an initializer runs one time, so
  /// it gets the holder.
  pub fn init_value(
    &mut self,
    expr: &'a Expression<'a>,
    site: Site,
    holder: Option<SymbolRef>,
  ) -> Value<'a> {
    match expr.without_parentheses() {
      Expression::ObjectExpression(obj) => Value::Object(ObjValue { site, node: obj, holder }),
      Expression::ArrayExpression(arr) => Value::Array(ArrValue { site, node: arr, holder }),
      Expression::RegExpLiteral(re) => Value::RegExp(RegExpValue { site, node: re, holder }),
      Expression::ClassExpression(class) => Value::Class(ClassValue { site, node: class, holder }),
      Expression::FunctionExpression(func) => Value::Function(FnValue {
        module: site.module,
        stmt: site.stmt,
        node: FnNode::Function(func),
        holder,
      }),
      Expression::ArrowFunctionExpression(arrow) => Value::Function(FnValue {
        module: site.module,
        stmt: site.stmt,
        node: FnNode::Arrow(arrow),
        holder,
      }),
      expr => self.value(expr, site),
    }
  }

  pub fn ident_value(&mut self, ident: &IdentifierReference<'a>, site: Site) -> Value<'a> {
    match self.resolve(site.module, ident) {
      Resolved::Global => match ident.name.as_str() {
        "undefined" => Value::Lit(Lit::Undefined),
        "NaN" => Value::Lit(Lit::Number(f64::NAN)),
        "Infinity" => Value::Lit(Lit::Number(f64::INFINITY)),
        _ => Value::UNKNOWN,
      },
      Resolved::Root(symbol_id) => {
        let canonical = self.env.canonical(site.module, symbol_id);
        self.binding_value(site, canonical)
      }
      Resolved::Local(symbol_id) => {
        self.local_value((site.module, symbol_id), ident.reference_id.get())
      }
      Resolved::None => Value::UNKNOWN,
    }
  }

  /// The value of a binding inside a function at the reference `ref_id`: a parameter, a
  /// function or class declaration, a `const` or `let` with an initializer, or a `var` that
  /// `LocalTdz` tracks. Other bindings inside functions are unknown.
  fn local_value(&mut self, key: LocalKey, ref_id: Option<ReferenceId>) -> Value<'a> {
    if self.state.is_reassigned(SymbolRef::from(key)) {
      return Value::UNKNOWN;
    }
    if let Some(param) = self.state.params.get(&key).copied() {
      return self.param_value(key, param);
    }
    if let Some(func) = self.state.local_fns.get(&key) {
      return Value::Function(*func);
    }
    if let Some(class) = self.state.local_classes.get(&key).copied() {
      return match ref_id {
        Some(ref_id) if self.is_local_read_safe(key, class.site, ref_id) => Value::Class(class),
        _ => Value::UNKNOWN,
      };
    }
    match ref_id {
      Some(ref_id) => self.local_init_value(key, ref_id),
      None => Value::UNKNOWN,
    }
  }

  /// A read of a `const` or `let` after the initialization sees the value of the initializer.
  /// The value covers every run of the declaration, because a literal in a function has no
  /// holder. The walk and the effect check record the initializer.
  fn local_init_value(&mut self, key: LocalKey, ref_id: ReferenceId) -> Value<'a> {
    let Some(local) = self.state.local_inits.get(&key).copied() else {
      return Value::UNKNOWN;
    };
    let symbol_ref = SymbolRef::from(key);
    if !self.is_local_read_safe(key, local.site, ref_id)
      || !self.state.active_bindings.insert(symbol_ref)
    {
      return Value::UNKNOWN;
    }
    let value = match local.pattern {
      None => self.init_value(local.init, local.site, None),
      Some(pattern) => {
        let source = self.value(local.init, local.site);
        self.pattern_binding_value(pattern, key.1, source, local.site)
      }
    };
    self.state.active_bindings.remove(&symbol_ref);
    value
  }

  /// Whether the reference `ref_id` to the local binding `key`, declared in the top-level
  /// statement of `site`, cannot see the binding before its initialization.
  fn is_local_read_safe(&mut self, key: LocalKey, site: Site, ref_id: ReferenceId) -> bool {
    let Some(facts) = self.env.module(key.0) else {
      return false;
    };
    let scoping = facts.scopes.scoping();
    let tdz = self.state.syntax.local_tdz.entry((key.0, site.stmt)).or_insert_with(|| {
      facts.stmt(site.stmt).map_or_else(LocalTdz::default, |stmt| LocalTdz::collect(stmt, scoping))
    });
    tdz.is_read_safe(scoping, key.1, ref_id)
  }

  /// The join of the arguments that the calls of the function pass to the parameter. Each call
  /// that can run is in `State::calls` by the end of the fixpoint, unless unknown code can call
  /// the function. Then the parameter is unknown.
  fn param_value(&mut self, key: LocalKey, param: ParamInfo<'a>) -> Value<'a> {
    self.state.param_reads.merge(ParamReads::One(key));
    if param.rest {
      return Value::UNKNOWN;
    }
    if let Some(value) = self.state.param_values.get(&key) {
      return value.clone();
    }
    if !self.state.active_params.insert(key) {
      return Value::UNKNOWN;
    }
    let saved_cut = std::mem::replace(&mut self.state.cut, false);
    let mut value = self.arg_join(param.module, param.func, param.index);
    // The default and the destructuring run in the function. The site is only used for init
    // safety, and a site in no statement is never init safe.
    let site = Site { module: param.module, stmt: StmtInfoIdx::from_usize(0), in_function: true };
    let default =
      param.func.params().items.get(param.index).and_then(|item| item.initializer.as_deref());
    if let Some(default) = default.filter(|_| param.has_default && value.may_be_undefined()) {
      // The default replaces `undefined`.
      let default = self.value(default, site);
      value = match value {
        Value::Lit(Lit::Undefined) => default,
        value => {
          let mut acc = Some(value);
          join_value(&mut acc, default);
          acc.unwrap_or(Value::UNKNOWN)
        }
      };
    }
    self.state.active_params.remove(&key);
    if let Some(pattern) = param.pattern {
      value = self.pattern_binding_value(pattern, key.1, value, site);
    }
    if std::mem::replace(&mut self.state.cut, saved_cut) {
      self.state.cut = true;
    } else {
      self.state.param_values.insert(key, value.clone());
    }
    value
  }

  /// The join of the values that the calls of a function pass at `index`. Unknown when unknown
  /// code can call the function.
  pub fn arg_join(&mut self, module: ModuleIdx, node: FnNode<'a>, index: usize) -> Value<'a> {
    let func = FnValue { module, stmt: StmtInfoIdx::from_usize(0), node, holder: None };
    if self.is_fn_escaped(module, node) || self.fn_uses_arguments(&func) {
      return Value::UNKNOWN;
    }
    // Evaluating an argument can append calls. Visit the original prefix in insertion order
    // without copying the whole list. New calls trigger another pass.
    let key = func.key();
    let Some(calls) = self.state.calls.get(&key) else {
      return Value::UNKNOWN;
    };
    let count = calls.len();
    if count == 1 {
      let record = calls[0];
      return self.arg_value(&record, index);
    }
    let (mut start, mut acc) = self.literal_arg_run(key, index, 0, count);
    if start == count || matches!(acc, Some(Value::Unknown(Truth::Any))) {
      return acc.unwrap_or(Value::UNKNOWN);
    }

    // A new call resets parameter and return summaries. When the remaining arguments
    // read a parameter (e.g. f(id(a)), f(id(b))), evaluate the first of them to refresh
    // it before checking the cached prefix. Do not evaluate calls out of order.
    let outer = std::mem::take(&mut self.state.param_reads);
    if self.state.arg_joins.get(&(key, index)).is_some_and(|p| p.dependency.is_some()) {
      let first = self.state.calls[&key][start];
      join_value(&mut acc, self.arg_value(&first, index));
      start += 1;
    }
    if let Some(prefix) = self.state.arg_joins.get(&(key, index))
      && prefix.len <= count
      && prefix.dependency.as_ref().is_none_or(|(param, old)| {
        self.state.param_values.get(param).is_some_and(|value| match (old, value) {
          (Value::Unknown(a), Value::Unknown(b)) | (Value::Prim(a), Value::Prim(b)) => a == b,
          _ => old.same(value),
        })
      })
    {
      if let Some((param, _)) = prefix.dependency {
        self.state.param_reads.merge(ParamReads::One(param));
      }
      start = prefix.len;
      acc = Some(prefix.value.clone());
    }
    // Different objects join to Unknown(Truthy). A later call can still omit the argument.
    let mut cursor = start;
    while cursor < count && !matches!(acc, Some(Value::Unknown(Truth::Any))) {
      let (end, run) = self.literal_arg_run(key, index, cursor, count);
      if let Some(value) = run {
        join_value(&mut acc, value);
        cursor = end;
      } else {
        let record = self.state.calls[&key][cursor];
        join_value(&mut acc, self.arg_value(&record, index));
        cursor += 1;
      }
    }
    let reads = self.state.finish_param_reads(outer);
    let value = acc.unwrap_or(Value::UNKNOWN);
    if self.state.fresh_summaries
      && !self.state.cut
      && count > start
      && !matches!(value, Value::Unknown(Truth::Any))
    {
      let dependency = match reads {
        ParamReads::None => None,
        ParamReads::One(param) => {
          let Some(current) = self.state.param_values.get(&param) else { return value };
          Some((param, current.clone()))
        }
        ParamReads::Untracked => return value,
      };
      self
        .state
        .arg_joins
        .insert((key, index), ArgJoin { len: count, value: value.clone(), dependency });
    }
    value
  }

  /// A property write cannot change the identity or truthiness of a literal. Keep
  /// each run separate so a preceding argument can change independently of it.
  /// See internal-docs/advanced-tree-shaking/implementation.md.
  fn literal_arg_run(
    &mut self,
    key: NodeKey,
    index: usize,
    start: usize,
    count: usize,
  ) -> (usize, Option<Value<'a>>) {
    let run = (key, index, start);
    let (cached, mut acc) = self
      .state
      .literal_arg_runs
      .get(&run)
      .filter(|(end, _)| *end <= count)
      .map_or((start, None), |(end, value)| (*end, Some(value.clone())));
    let mut end = cached;
    while end < count {
      let record = self.state.calls[&key][end];
      let CallArgs::Ast(args) = record.args else { break };
      if let Some(arg) = args.get(index)
        && !arg.as_expression().is_some_and(|expr| self.is_literal_arg(expr, record.site))
      {
        break;
      }
      // arg_value also checks for a spread before a literal or missing argument.
      join_value(&mut acc, self.arg_value(&record, index));
      end += 1;
      if matches!(acc, Some(Value::Unknown(Truth::Any))) {
        // A depth limit can also give UNKNOWN. Do not persist it across passes.
        return (end, acc);
      }
    }
    // A general prefix can advance by one call at a time. Avoid a cache entry per call.
    if end > cached
      && end - start > 1
      && let Some(value) = &acc
    {
      self.state.literal_arg_runs.insert(run, (end, value.clone()));
    }
    (end, acc)
  }

  fn is_literal_arg(&mut self, expr: &'a Expression<'a>, site: Site) -> bool {
    let literal = |expr: &Expression<'_>| {
      matches!(expr, Expression::ObjectExpression(_) | Expression::ArrayExpression(_))
        || expr.is_literal()
    };
    let Expression::Identifier(ident) = expr else { return literal(expr) };
    // mark_reassigned invalidates runs that use a literal's binding. Destructuring
    // also reads properties that can change without a reassignment.
    let Some(init) = self.ident_init(ident, site) else { return false };
    if init.pattern.is_some() || !literal(init.init) {
      return false;
    }
    self.state.binding_mut((init.site.module, init.symbol_id).into()).used_in_literal_run = true;
    true
  }

  /// The value that a call passes at `index`.
  pub fn arg_value(&mut self, record: &CallRecord<'a>, index: usize) -> Value<'a> {
    match record.args {
      CallArgs::Ast(args) => {
        for (i, arg) in args.iter().enumerate() {
          match arg {
            Argument::SpreadElement(_) => return Value::UNKNOWN,
            arg if i == index => return self.value(arg.to_expression(), record.site),
            _ => {}
          }
        }
        Value::Lit(Lit::Undefined)
      }
      CallArgs::Each { arr } => match index {
        0 => self.element_join(&arr),
        1 => Value::PRIM,
        2 => Value::Array(arr),
        _ => Value::Lit(Lit::Undefined),
      },
      CallArgs::Reduce { arr, callback, .. } => match index {
        0 => self.accumulator_value(callback),
        1 => self.element_join(&arr),
        2 => Value::PRIM,
        3 => Value::Array(arr),
        _ => Value::Lit(Lit::Undefined),
      },
      CallArgs::Compare { arr } => match index {
        0 | 1 => self.element_join(&arr),
        _ => Value::Lit(Lit::Undefined),
      },
    }
  }

  /// The join of the elements of the arrays of the literal. A hole gives `undefined`, because
  /// some methods visit holes.
  pub fn element_join(&mut self, arr: &ArrValue<'a>) -> Value<'a> {
    let mut acc = None;
    let known = self.each_element(arr, &mut |_, value| {
      join_value(&mut acc, value);
      !matches!(acc, Some(Value::Unknown(_)))
    });
    if known { acc.unwrap_or(Value::UNKNOWN) } else { Value::UNKNOWN }
  }

  /// Call `f` with each value that an element of the arrays of the literal can have: an element
  /// of the literal, an element of a spread that `each_spread_value` knows, and a value that a
  /// visited write puts in an element. A hole gives `undefined`. Returns `false` when `f` does,
  /// or when the analysis does not know the elements.
  pub fn each_element(
    &mut self,
    arr: &ArrValue<'a>,
    f: &mut dyn FnMut(&mut Self, Value<'a>) -> bool,
  ) -> bool {
    if self.is_array_escaped(arr) || !self.is_array_values_known(arr) {
      return false;
    }
    if self.state.depth >= MAX_DEPTH {
      return false;
    }
    self.state.depth += 1;
    let known = self.each_element_inner(arr, f);
    self.state.depth -= 1;
    known
  }

  fn each_element_inner(
    &mut self,
    arr: &ArrValue<'a>,
    f: &mut dyn FnMut(&mut Self, Value<'a>) -> bool,
  ) -> bool {
    for element in &arr.node.elements {
      let known = match element {
        ArrayExpressionElement::SpreadElement(spread) => {
          self.each_spread_value(&spread.argument, arr.site, f)
        }
        ArrayExpressionElement::Elision(_) => f(self, Value::Lit(Lit::Undefined)),
        element => {
          let value = self.init_value(element.to_expression(), arr.site, arr.holder);
          f(self, value)
        }
      };
      if !known {
        return false;
      }
    }
    let writes = self.state.element_writes.get(&arr.key()).cloned().unwrap_or_default();
    for write in writes {
      let known = match write.values {
        ElementValues::Expr(expr) => {
          let value = self.value(expr, write.site);
          f(self, value)
        }
        ElementValues::Args(args) => args.iter().all(|arg| match arg {
          Argument::SpreadElement(spread) => {
            self.each_spread_value(&spread.argument, write.site, &mut *f)
          }
          arg => {
            let value = self.value(arg.to_expression(), write.site);
            f(self, value)
          }
        }),
        ElementValues::Hole => f(self, Value::Lit(Lit::Undefined)),
      };
      if !known {
        return false;
      }
    }
    true
  }

  /// Call `f` with each value that a spread of `expr` gives. The analysis knows the values only
  /// for an array literal, whose iterator is the builtin one, and for a string, whose values are
  /// strings.
  fn each_spread_value(
    &mut self,
    expr: &'a Expression<'a>,
    site: Site,
    f: &mut dyn FnMut(&mut Self, Value<'a>) -> bool,
  ) -> bool {
    match self.value(expr, site) {
      Value::Array(arr) => self.each_element(&arr, f),
      Value::Lit(Lit::Str(_)) => f(self, Value::PRIM),
      _ => false,
    }
  }

  /// The accumulator of `reduce`: the start value, or a value that the callback returns. The
  /// analysis assumes that the accumulator is a primitive, and checks that the callback then
  /// returns a primitive. The parameter has one value for all calls of the callback, so the
  /// assumption is valid only when each call passes a primitive: each other `reduce` call starts
  /// with a primitive, and each other call passes one. A failed check clears the results that
  /// depend on the assumption.
  fn accumulator_value(&mut self, callback: FnValue<'a>) -> Value<'a> {
    self.state.param_reads = ParamReads::Untracked;
    let acc_key = match callback.node.params().items.first().map(|item| &item.pattern) {
      Some(BindingPattern::BindingIdentifier(id)) => id.symbol_id.get(),
      _ => None,
    };
    let Some(symbol_id) = acc_key else {
      return Value::UNKNOWN;
    };
    let records = self
      .state
      .calls
      .get(&callback.key())
      .map(|calls| calls.values().copied().collect::<Vec<_>>())
      .unwrap_or_default();
    let starts_primitive = records.iter().all(|record| {
      let start = match record.args {
        CallArgs::Reduce { initial: Some(initial), .. } => self.value(initial, record.site),
        CallArgs::Reduce { arr, initial: None, .. } => self.element_join(&arr),
        _ => self.arg_value(record, 0),
      };
      start.is_primitive()
    });
    if !starts_primitive {
      return Value::UNKNOWN;
    }
    let key = (callback.module, symbol_id);
    self.state.param_values.insert(key, Value::PRIM);
    if self.return_value(callback).is_primitive() {
      return Value::PRIM;
    }
    self.state.clear_caches();
    Value::UNKNOWN
  }

  /// The value of the binding `symbol_id` in `pattern`, when `source` is the destructured value.
  fn pattern_binding_value(
    &mut self,
    pattern: &BindingPattern<'a>,
    symbol_id: SymbolId,
    source: Value<'a>,
    site: Site,
  ) -> Value<'a> {
    let PatternPath::Keys(keys) = pattern_path(pattern, symbol_id) else {
      return Value::UNKNOWN;
    };
    let mut value = source;
    for key in keys {
      value = self.member_value(value, Some(&key), site);
    }
    value
  }

  /// Whether unknown code can call the function, or read its parameters or what it returns.
  pub fn is_fn_escaped(&self, module: ModuleIdx, node: FnNode<'a>) -> bool {
    if self.state.entity((module, node.node_id())).is_some_and(|entity| entity.escaped) {
      return true;
    }
    let FnNode::Function(func) = node else {
      return false;
    };
    if !func.is_function_declaration() {
      return false;
    }
    let Some(holder) = self.fn_decl_holder(module, func) else {
      return true;
    };
    self.state.bindings.get(&holder).is_some_and(|facts| {
      facts.demand.whole || CALL_KEYS.iter().any(|key| facts.demand.children.contains_key(*key))
    })
  }

  /// Whether a demand on a function value lets code call it in a way that the analysis does
  /// not see.
  pub fn is_call_revealing(demand: &super::facts::PathTree) -> bool {
    demand.whole || CALL_KEYS.iter().any(|key| demand.children.contains_key(*key))
  }

  /// The binding that a function declaration creates.
  fn fn_decl_holder(&self, module: ModuleIdx, func: &Function<'a>) -> Option<SymbolRef> {
    let symbol_id = match func.id.as_ref() {
      Some(id) => id.symbol_id.get()?,
      None => self.env.module(module)?.module.default_export_ref.symbol,
    };
    Some(self.symbol_key(module, symbol_id))
  }

  /// The key of the facts of a binding: the canonical ref for a top-level binding, and its own
  /// ref for a binding inside a function.
  pub fn symbol_key(&self, module: ModuleIdx, symbol_id: SymbolId) -> SymbolRef {
    let symbol_ref = SymbolRef::from((module, symbol_id));
    if self.env.symbols.is_declared_in_root_scope(symbol_ref) {
      self.env.canonical(module, symbol_id)
    } else {
      symbol_ref
    }
  }

  /// Record the parameters of a function, so that reads of them find their values.
  pub fn register_params(&mut self, func: &FnValue<'a>) {
    if !self.state.registered_fns.insert(func.key()) {
      return;
    }
    let params = func.node.params();
    let mut add = |pattern: &'a BindingPattern<'a>, index: usize, rest: bool, has_default: bool| {
      let nested = !matches!(pattern, BindingPattern::BindingIdentifier(_));
      for id in pattern.get_binding_identifiers() {
        if let Some(symbol_id) = id.symbol_id.get() {
          self.state.params.insert(
            (func.module, symbol_id),
            ParamInfo {
              module: func.module,
              func: func.node,
              index,
              pattern: nested.then_some(pattern),
              rest,
              has_default,
            },
          );
        }
      }
    };
    for (index, item) in params.items.iter().enumerate() {
      add(&item.pattern, index, false, item.initializer.is_some());
    }
    if let Some(rest) = &params.rest {
      add(&rest.rest.argument, params.items.len(), true, false);
    }
  }

  /// Record the function and class declarations of a statement list inside a function or a
  /// block. The functions are initialized when the list starts, and a class when its
  /// declaration ends.
  pub fn register_local_fns(&mut self, stmts: &'a [Statement<'a>], site: Site) {
    let Some(facts) = self.env.module(site.module) else {
      return;
    };
    let scoping = facts.scopes.scoping();
    let local = |symbol_id: SymbolId| {
      !self.env.symbols.is_declared_in_root_scope((site.module, symbol_id).into())
        && scoping.symbol_redeclarations(symbol_id).is_empty()
    };
    for stmt in stmts {
      match stmt {
        Statement::FunctionDeclaration(func) => {
          if let Some(symbol_id) = func.id.as_ref().and_then(|id| id.symbol_id.get())
            && local(symbol_id)
          {
            let key = (site.module, symbol_id);
            self.state.local_fns.entry(key).or_insert(FnValue {
              module: site.module,
              stmt: site.stmt,
              node: FnNode::Function(func),
              holder: Some(SymbolRef::from(key)),
            });
          }
        }
        Statement::ClassDeclaration(class) => {
          if let Some(symbol_id) = class.id.as_ref().and_then(|id| id.symbol_id.get())
            && local(symbol_id)
          {
            self.state.local_classes.entry((site.module, symbol_id)).or_insert(ClassValue {
              site,
              node: class,
              holder: None,
            });
          }
        }
        _ => {}
      }
    }
  }

  /// The value of a binding at `site`. It is the value of the initializer only when nothing
  /// writes the binding and `site` cannot see it uninitialized.
  pub fn binding_value(&mut self, site: Site, canonical: SymbolRef) -> Value<'a> {
    if let Some(module) = self.env.namespace_module(canonical) {
      return Value::Namespace(module);
    }
    let Some(decl) = self.env.decl(canonical) else {
      return Value::UNKNOWN;
    };
    if !decl.unique
      || self.state.is_reassigned(canonical)
      || !self.env.is_init_safe(site, canonical, &decl)
    {
      return Value::UNKNOWN;
    }
    match decl.init {
      Init::Function(func) => Value::Function(FnValue {
        module: canonical.owner,
        stmt: decl.stmt,
        node: FnNode::Function(func),
        holder: Some(canonical),
      }),
      Init::Class(class) => Value::Class(ClassValue {
        site: Site { module: canonical.owner, stmt: decl.stmt, in_function: false },
        node: class,
        holder: Some(canonical),
      }),
      Init::None => match decl.kind {
        DeclKind::Var | DeclKind::Let => Value::Lit(Lit::Undefined),
        _ => Value::UNKNOWN,
      },
      Init::Expr(expr) => {
        if !matches!(decl.kind, DeclKind::Var | DeclKind::Let | DeclKind::Const | DeclKind::Default)
          || !self.state.active_bindings.insert(canonical)
        {
          return Value::UNKNOWN;
        }
        let decl_site = Site { module: canonical.owner, stmt: decl.stmt, in_function: false };
        let value = self.init_value(expr, decl_site, Some(canonical));
        self.state.active_bindings.remove(&canonical);
        value
      }
      Init::Pattern(expr, pattern) => {
        if !self.state.active_bindings.insert(canonical) {
          return Value::UNKNOWN;
        }
        let decl_site = Site { module: canonical.owner, stmt: decl.stmt, in_function: false };
        let source = self.value(expr, decl_site);
        let value = self.pattern_binding_value(pattern, canonical.symbol, source, decl_site);
        self.state.active_bindings.remove(&canonical);
        value
      }
    }
  }

  /// The initializer whose value a read of `ident` gets: a `var`, `let`, or `const` binding with
  /// an initializer that no code writes, read after the initialization. The checks are the same
  /// as in `binding_value` and `local_init_value`.
  pub fn ident_init(
    &mut self,
    ident: &IdentifierReference<'a>,
    site: Site,
  ) -> Option<IdentInit<'a>> {
    match self.resolve(site.module, ident) {
      Resolved::Root(symbol_id) => {
        let canonical = self.env.canonical(site.module, symbol_id);
        if self.env.namespace_module(canonical).is_some() {
          return None;
        }
        let decl = self.env.decl(canonical)?;
        if !decl.unique
          || !matches!(decl.kind, DeclKind::Var | DeclKind::Let | DeclKind::Const)
          || self.state.is_reassigned(canonical)
          || !self.env.is_init_safe(site, canonical, &decl)
        {
          return None;
        }
        let (init, pattern) = match decl.init {
          Init::Expr(expr) => (expr, None),
          Init::Pattern(expr, pattern) => (expr, Some(pattern)),
          _ => return None,
        };
        let site = Site { module: canonical.owner, stmt: decl.stmt, in_function: false };
        Some(IdentInit { init, pattern, symbol_id: canonical.symbol, site })
      }
      Resolved::Local(symbol_id) => {
        let key = (site.module, symbol_id);
        if self.state.is_reassigned(SymbolRef::from(key)) {
          return None;
        }
        let local = self.state.local_inits.get(&key).copied()?;
        if !self.is_local_read_safe(key, local.site, ident.reference_id.get()?) {
          return None;
        }
        Some(IdentInit { init: local.init, pattern: local.pattern, symbol_id, site: local.site })
      }
      Resolved::Global | Resolved::None => None,
    }
  }

  pub fn member_key(&mut self, member: &'a MemberExpression<'a>, site: Site) -> Option<CompactStr> {
    match member {
      MemberExpression::StaticMemberExpression(member) => {
        Some(CompactStr::new(member.property.name.as_str()))
      }
      MemberExpression::ComputedMemberExpression(member) => {
        self.computed_key(&member.expression, site)
      }
      MemberExpression::PrivateFieldExpression(_) => None,
    }
  }

  /// The property key that `expr` converts to, when its value is a known primitive.
  pub fn computed_key(&mut self, expr: &'a Expression<'a>, site: Site) -> Option<CompactStr> {
    lit_key(self.value(expr, site))
  }

  /// The keys that a write to `member` can name: its key, or each key that a `for...of` loop
  /// variable takes from the elements of an array literal. `None` when the analysis does not
  /// know them.
  pub fn member_keys(
    &mut self,
    member: &'a MemberExpression<'a>,
    site: Site,
  ) -> Option<Vec<CompactStr>> {
    if let Some(key) = self.member_key(member, site) {
      return Some(vec![key]);
    }
    let MemberExpression::ComputedMemberExpression(computed) = member else {
      return None;
    };
    let Expression::Identifier(ident) = computed.expression.without_parentheses() else {
      return None;
    };
    let Resolved::Local(symbol_id) = self.resolve(site.module, ident) else {
      return None;
    };
    let key = (site.module, symbol_id);
    let var = self.state.loop_vars.get(&key).copied()?;
    if self.state.is_reassigned(SymbolRef::from(key)) {
      return None;
    }
    let Value::Array(arr) = self.value(var.right, var.site) else {
      return None;
    };
    let mut keys = Vec::new();
    let known = self.each_element(&arr, &mut |_, value| match lit_key(value) {
      Some(key) => {
        keys.push(key);
        true
      }
      None => false,
    });
    known.then_some(keys)
  }

  pub fn property_key(
    &mut self,
    prop: &'a ObjectPropertyKind<'a>,
    site: Site,
  ) -> Option<CompactStr> {
    self.key_name(prop.key()?, site)
  }

  pub fn binding_key(&mut self, prop: &'a BindingProperty<'a>, site: Site) -> Option<CompactStr> {
    self.key_name(&prop.key, site)
  }

  fn key_name(&mut self, key: &'a PropertyKey<'a>, site: Site) -> Option<CompactStr> {
    match key.as_expression() {
      Some(key) => self.computed_key(key, site),
      None => static_key_name(key),
    }
  }

  pub fn member_value(&mut self, object: Value<'a>, key: Option<&str>, site: Site) -> Value<'a> {
    let Some(key) = key else {
      return Value::UNKNOWN;
    };
    match object {
      Value::Object(obj) => self.object_property_value(obj, key),
      Value::Array(arr) => self.array_property_value(arr, key),
      Value::Class(class) => self.class_static_value(class, key),
      Value::Namespace(module) => match self.env.namespace_export(module, key) {
        Some(export) => self.binding_value(site, export),
        None if self.env.namespace_has(module, key) == Some(false) => Value::Lit(Lit::Undefined),
        None => Value::UNKNOWN,
      },
      Value::Lit(Lit::Str(value)) if key == "length" => {
        #[expect(clippy::cast_precision_loss)]
        let length = value.encode_utf16().count() as f64;
        Value::Lit(Lit::Number(length))
      }
      _ => Value::UNKNOWN,
    }
  }

  /// A wrapped binding may still be uninitialized. In that case the member access throws
  /// before the call, so only the initialized object can be passed as `this`. This says nothing
  /// about the value or effects of the call. See internal-docs/advanced-tree-shaking/design.md.
  pub fn wrapped_method_ignores_this(
    &mut self,
    receiver: &'a Expression<'a>,
    key: &str,
    site: Site,
  ) -> bool {
    let Expression::Identifier(ident) = receiver.without_parentheses() else { return false };
    let Resolved::Root(symbol) = self.resolve(site.module, ident) else { return false };
    let binding = self.env.canonical(site.module, symbol);
    if self.env.metas[binding.owner].wrap_kind() != WrapKind::Esm {
      return false;
    }
    let Some(decl) = self.env.decl(binding) else { return false };
    if !decl.unique || decl.kind != DeclKind::Const || self.state.is_reassigned(binding) {
      return false;
    }
    let Init::Expr(init) = decl.init else { return false };
    let Expression::ObjectExpression(node) = init.without_parentheses() else { return false };
    let site = Site { module: binding.owner, stmt: decl.stmt, in_function: false };
    let object = ObjValue { site, node, holder: Some(binding) };
    matches!(self.object_property_value(object, key), Value::Function(func) if !self.fn_uses_this(&func))
  }

  fn object_property_value(&mut self, obj: ObjValue<'a>, key: &str) -> Value<'a> {
    if key == "__proto__" || self.is_object_escaped(&obj) || self.is_key_deopted(&obj, key) {
      return Value::UNKNOWN;
    }
    match self.own_slot(&obj, key) {
      Slot::Data(prop) => self.init_value(&prop.value, obj.site, obj.holder),
      Slot::Method(prop) => Value::Function(method_fn(&obj, prop)),
      // A getter that does not read `this` returns the same value for each object.
      Slot::Accessor { get: Some(getter), .. } => self.return_value(method_fn(&obj, getter)),
      Slot::Accessor { get: None, .. } => Value::Lit(Lit::Undefined),
      Slot::Missing => match self.proto_of(&obj) {
        // Code can add a key to `Object.prototype`. Like rollup, the analysis assumes that the
        // key is not an array index. See internal-docs/advanced-tree-shaking/design.md.
        Proto::Default if array_index(key).is_none() => Value::UNKNOWN,
        Proto::Default | Proto::Null => Value::Lit(Lit::Undefined),
        Proto::Object(proto) => {
          if self.state.depth >= MAX_DEPTH {
            return Value::UNKNOWN;
          }
          self.state.depth += 1;
          let value = self.object_property_value(proto, key);
          self.state.depth -= 1;
          value
        }
        Proto::Unknown => Value::UNKNOWN,
      },
      Slot::Unknown => Value::UNKNOWN,
    }
  }

  /// An element or the length of an array literal. Other keys are inherited methods.
  fn array_property_value(&mut self, arr: ArrValue<'a>, key: &str) -> Value<'a> {
    if self.is_array_escaped(&arr) || self.is_entity_key_deopted(arr.key(), key) {
      return Value::UNKNOWN;
    }
    let elements = &arr.node.elements;
    let first_spread = elements
      .iter()
      .position(|element| matches!(element, ArrayExpressionElement::SpreadElement(_)));
    if key == "length" {
      #[expect(clippy::cast_precision_loss)]
      return match first_spread {
        Some(_) => Value::UNKNOWN,
        None => Value::Lit(Lit::Number(elements.len() as f64)),
      };
    }
    let Some(index) = array_index(key) else {
      return Value::UNKNOWN;
    };
    if first_spread.is_some_and(|spread| spread <= index) {
      return Value::UNKNOWN;
    }
    match elements.get(index) {
      // A hole and an index past the end find no element in the prototype chain.
      None | Some(ArrayExpressionElement::Elision(_)) => Value::Lit(Lit::Undefined),
      Some(element) => self.init_value(element.to_expression(), arr.site, arr.holder),
    }
  }

  /// Whether unknown code can see the array.
  pub fn is_array_escaped(&self, arr: &ArrValue<'a>) -> bool {
    self.state.all_objects_deopted
      || self.state.entity(arr.key()).is_some_and(|entity| entity.escaped)
      || arr.holder.is_some_and(|holder| self.state.is_escaped(holder))
  }

  /// Whether the elements and the length of the arrays of the literal are the ones that the
  /// literal creates: no visited write or `delete` changed an index or `length`.
  pub fn is_array_shape_known(&self, arr: &ArrValue<'a>) -> bool {
    self.state.entity(arr.key()).is_none_or(|entity| {
      !entity.all_keys_deopted
        && !entity.deopted_keys.iter().any(|key| key == "length" || array_index(key).is_some())
    })
  }

  /// Whether each element of the arrays of the literal is a value that the literal creates, or
  /// a hole when the literal has one. A method can have moved or removed elements.
  pub fn is_array_values_known(&self, arr: &ArrValue<'a>) -> bool {
    self.state.entity(arr.key()).is_none_or(|entity| !entity.new_elements)
  }

  /// Whether unknown code can see the regular expression object.
  pub fn is_regexp_escaped(&self, re: &RegExpValue<'a>) -> bool {
    self.state.all_objects_deopted
      || self.state.entity(re.key()).is_some_and(|entity| entity.escaped)
      || re.holder.is_some_and(|holder| self.state.is_escaped(holder))
  }

  /// Whether a visited write or `delete` can have changed the property `key` of the objects of
  /// the literal.
  pub fn is_key_deopted(&self, obj: &ObjValue<'a>, key: &str) -> bool {
    self
      .state
      .entity(obj.key())
      .is_some_and(|entity| entity.all_keys_deopted || entity.deopted_keys.contains(key))
  }

  /// Whether a visited `delete` can remove the property `key` of the objects of the literal. A
  /// `delete` with an unknown key makes the objects escape.
  pub fn is_key_deleted(&self, obj: &ObjValue<'a>, key: &str) -> bool {
    self
      .state
      .entity(obj.key())
      .is_some_and(|entity| entity.all_keys_deopted || entity.deleted_keys.contains(key))
  }

  /// The own property `key` that the literal defines. The last definition of a key wins. A
  /// getter and a setter of one key make one accessor property, and a data property between
  /// them splits them.
  pub fn own_slot(&mut self, obj: &ObjValue<'a>, key: &str) -> Slot<'a> {
    let mut get: Option<&'a ObjectMethodProperty<'a>> = None;
    let mut set: Option<&'a ObjectMethodProperty<'a>> = None;
    for prop in obj.node.properties.iter().rev() {
      if is_proto_setter(prop) {
        continue;
      }
      match self.property_key(prop, obj.site) {
        Some(name) if name == key => {}
        Some(_) => continue,
        None => return Slot::Unknown,
      }
      match prop {
        ObjectPropertyKind::MethodProperty(method) if method.kind == ObjectMethodKind::Get => {
          get.get_or_insert(method);
        }
        ObjectPropertyKind::MethodProperty(method) if method.kind == ObjectMethodKind::Set => {
          set.get_or_insert(method);
        }
        _ if get.is_some() || set.is_some() => break,
        ObjectPropertyKind::ObjectProperty(prop) => return Slot::Data(prop),
        ObjectPropertyKind::MethodProperty(method) => return Slot::Method(method),
        ObjectPropertyKind::SpreadProperty(_) => return Slot::Unknown,
      }
    }
    if get.is_none() && set.is_none() { Slot::Missing } else { Slot::Accessor { get, set } }
  }

  /// Whether the literal can have a property whose key the analysis does not know, such as a
  /// symbol: a spread, a computed key that is not a known primitive, or a visited write with an
  /// unknown key.
  pub fn has_unknown_keys(&mut self, obj: &ObjValue<'a>) -> bool {
    self.state.entity(obj.key()).is_some_and(|entity| entity.all_keys_deopted)
      || obj
        .node
        .properties
        .iter()
        .any(|prop| !is_proto_setter(prop) && self.property_key(prop, obj.site).is_none())
  }

  /// The prototype that an object literal sets with `__proto__: value`.
  pub fn proto_of(&mut self, obj: &ObjValue<'a>) -> Proto<'a> {
    let proto = obj.node.properties.iter().find_map(|prop| match prop {
      ObjectPropertyKind::ObjectProperty(data) if is_proto_setter(prop) => Some(&data.value),
      _ => None,
    });
    let Some(proto) = proto else {
      return Proto::Default;
    };
    match self.init_value(proto, obj.site, obj.holder) {
      Value::Lit(Lit::Null) => Proto::Null,
      Value::Object(proto) => Proto::Object(proto),
      _ => Proto::Unknown,
    }
  }

  /// Whether unknown code can see the object. Then every property of it is unknown.
  pub fn is_object_escaped(&mut self, obj: &ObjValue<'a>) -> bool {
    self.is_object_reached(obj) || self.object_uses_this(obj.site.module, obj.node)
  }

  /// Whether unknown code can reach the object. Unlike `is_object_escaped`, a method that reads
  /// `this` does not count: such a method changes the object only when code calls it with the
  /// object as `this`, and the walk of such a call in included code makes the object escape.
  pub fn is_object_reached(&self, obj: &ObjValue<'a>) -> bool {
    self.state.all_objects_deopted
      || self.state.entity(obj.key()).is_some_and(|entity| entity.escaped)
      || obj.holder.is_some_and(|holder| self.state.is_escaped(holder))
  }

  /// Whether a method of the object reads `this` or `super`, which can change the object.
  pub fn object_uses_this(&mut self, module: ModuleIdx, obj: &'a ObjectExpression<'a>) -> bool {
    *self
      .state
      .syntax
      .uses_this
      .entry((module, obj.node_id()))
      .or_insert_with(|| collect::object_uses_this(obj))
  }

  pub fn fn_uses_this(&mut self, func: &FnValue<'a>) -> bool {
    let FnNode::Function(node) = func.node else {
      return false;
    };
    *self
      .state
      .syntax
      .uses_this
      .entry(func.key())
      .or_insert_with(|| collect::function_uses_this(node))
  }

  pub fn fn_uses_arguments(&mut self, func: &FnValue<'a>) -> bool {
    let FnNode::Function(node) = func.node else {
      return false;
    };
    *self
      .state
      .syntax
      .uses_arguments
      .entry(func.key())
      .or_insert_with(|| collect::function_uses_arguments(node))
  }

  /// Whether a catching `try` block in `func` can call the argument at `index`. `None` is an
  /// argument at an unknown position, after a spread argument.
  pub fn is_arg_caught(&mut self, func: &FnValue<'a>, index: Option<usize>) -> bool {
    if !self.env.try_catch_deoptimization {
      return false;
    }
    let node = func.node;
    self
      .state
      .syntax
      .caught_params
      .entry(func.key())
      .or_insert_with(|| {
        collect::caught_params(
          node.params(),
          node.body_statements(),
          matches!(node, FnNode::Function(_)),
        )
      })
      .contains(node.params(), index)
  }

  /// The value that every call of `func` returns, if it is the same for every call.
  pub fn return_value(&mut self, func: FnValue<'a>) -> Value<'a> {
    let key = func.key();
    if let Some((value, reads)) = self.state.return_values.get(&key) {
      self.state.param_reads.merge(*reads);
      return value.clone();
    }
    if func.node.is_async() || func.node.is_generator() || self.state.active_returns.contains(&key)
    {
      return Value::UNKNOWN;
    }
    if self.state.retrying && self.state.depth >= DEFER_DEPTH {
      self.defer_summary(Summary::Return(func));
      return Value::UNKNOWN;
    }
    if self.state.depth >= MAX_DEPTH {
      return Value::UNKNOWN;
    }
    self.state.active_returns.insert(key);
    let outer = std::mem::take(&mut self.state.param_reads);
    let saved_cut = std::mem::replace(&mut self.state.cut, false);
    self.state.depth += 1;
    self.register_params(&func);
    let site = func.body_site();
    let value = match func.node.expression_body() {
      Some(expr) => self.value(expr, site),
      None => {
        let mut acc = None;
        if self.collect_returns(func.node.body_statements(), site, &mut acc) == Flow::Normal {
          merge_value(&mut acc, Value::Lit(Lit::Undefined));
        }
        acc.unwrap_or(Value::UNKNOWN)
      }
    };
    self.state.depth -= 1;
    self.state.active_returns.remove(&key);
    let reads = self.state.finish_param_reads(outer);
    if std::mem::replace(&mut self.state.cut, saved_cut) {
      self.state.cut = true;
    } else {
      self.state.return_values.insert(key, (value.clone(), reads));
    }
    value
  }

  fn collect_returns(
    &mut self,
    stmts: &'a [Statement<'a>],
    site: Site,
    acc: &mut Option<Value<'a>>,
  ) -> Flow {
    self.register_local_fns(stmts, site);
    for stmt in stmts {
      if self.collect_returns_in(stmt, site, acc) == Flow::Abrupt {
        return Flow::Abrupt;
      }
    }
    Flow::Normal
  }

  fn collect_returns_in(
    &mut self,
    stmt: &'a Statement<'a>,
    site: Site,
    acc: &mut Option<Value<'a>>,
  ) -> Flow {
    match stmt {
      Statement::ReturnStatement(ret) => {
        let value =
          ret.argument.as_ref().map_or(Value::Lit(Lit::Undefined), |arg| self.value(arg, site));
        merge_value(acc, value);
        Flow::Abrupt
      }
      Statement::ThrowStatement(_) => Flow::Abrupt,
      Statement::BlockStatement(block) => self.collect_returns(&block.body, site, acc),
      Statement::IfStatement(if_stmt) => match self.value(&if_stmt.test, site).truthy() {
        Some(true) => self.collect_returns_in(&if_stmt.consequent, site, acc),
        Some(false) => if_stmt
          .alternate
          .as_ref()
          .map_or(Flow::Normal, |alt| self.collect_returns_in(alt, site, acc)),
        None => {
          let consequent = self.collect_returns_in(&if_stmt.consequent, site, acc);
          let alternate = if_stmt
            .alternate
            .as_ref()
            .map_or(Flow::Normal, |alt| self.collect_returns_in(alt, site, acc));
          if consequent == Flow::Abrupt && alternate == Flow::Abrupt {
            Flow::Abrupt
          } else {
            Flow::Normal
          }
        }
      },
      stmt if collect::contains_return(stmt) => {
        // A `return` inside a loop, `switch`, `try`, or label: give up.
        *acc = Some(Value::UNKNOWN);
        Flow::Normal
      }
      _ => Flow::Normal,
    }
  }

  fn unary_value(&mut self, unary: &'a UnaryExpression<'a>, site: Site) -> Value<'a> {
    match unary.operator {
      UnaryOperator::Void => Value::Lit(Lit::Undefined),
      UnaryOperator::LogicalNot => self
        .value(&unary.argument, site)
        .truthy()
        .map_or(Value::PRIM, |truthy| Value::Lit(Lit::Bool(!truthy))),
      UnaryOperator::Typeof => match self.value(&unary.argument, site) {
        Value::Lit(lit) => Value::Lit(Lit::Str(CompactStr::new(lit.type_of()))),
        Value::Object(_) | Value::Array(_) | Value::RegExp(_) | Value::Namespace(_) => {
          Value::Lit(Lit::Str(CompactStr::new("object")))
        }
        Value::Function(_) | Value::Class(_) => Value::Lit(Lit::Str(CompactStr::new("function"))),
        Value::Symbol => Value::Lit(Lit::Str(CompactStr::new("symbol"))),
        Value::Prim(_) | Value::Unknown(_) => Value::PRIM,
      },
      UnaryOperator::UnaryNegation | UnaryOperator::UnaryPlus | UnaryOperator::BitwiseNot => {
        // A BigInt or an object can make the result a BigInt.
        let argument = self.value(&unary.argument, site);
        let Value::Lit(lit) = argument else {
          return if argument.is_primitive() { Value::PRIM } else { Value::UNKNOWN };
        };
        match lit.to_number() {
          Some(number) => Value::Lit(Lit::Number(match unary.operator {
            UnaryOperator::UnaryNegation => -number,
            UnaryOperator::UnaryPlus => number,
            _ => f64::from(!to_int32(number)),
          })),
          None => Value::PRIM,
        }
      }
      UnaryOperator::Delete => Value::PRIM,
    }
  }

  fn binary_value(&mut self, binary: &'a BinaryExpression<'a>, site: Site) -> Value<'a> {
    if binary.operator == BinaryOperator::In {
      let key = self.computed_key(&binary.left, site);
      return match (key, self.value(&binary.right, site)) {
        (Some(key), Value::Namespace(module)) => {
          self.env.namespace_has(module, &key).map_or(Value::PRIM, |has| Value::Lit(Lit::Bool(has)))
        }
        _ => Value::PRIM,
      };
    }
    let left = self.value(&binary.left, site);
    let right = self.value(&binary.right, site);
    let bool_value = match binary.operator {
      BinaryOperator::StrictEquality => strict_equals(&left, &right),
      BinaryOperator::StrictInequality => strict_equals(&left, &right).map(|equal| !equal),
      BinaryOperator::Equality | BinaryOperator::Inequality => {
        let equal = match (&left, &right) {
          (Value::Lit(a), Value::Lit(b)) => a.loose_eq(b),
          _ => None,
        };
        if binary.operator == BinaryOperator::Equality { equal } else { equal.map(|equal| !equal) }
      }
      BinaryOperator::LessThan
      | BinaryOperator::LessEqualThan
      | BinaryOperator::GreaterThan
      | BinaryOperator::GreaterEqualThan => match (&left, &right) {
        (Value::Lit(Lit::Str(a)), Value::Lit(Lit::Str(b))) => {
          // Strings compare by UTF-16 code units.
          let order = a.encode_utf16().cmp(b.encode_utf16());
          Some(match binary.operator {
            BinaryOperator::LessThan => order.is_lt(),
            BinaryOperator::LessEqualThan => order.is_le(),
            BinaryOperator::GreaterThan => order.is_gt(),
            _ => order.is_ge(),
          })
        }
        (Value::Lit(a), Value::Lit(b)) => match (a.to_number(), b.to_number()) {
          // A comparison with `NaN` is false.
          (Some(a), Some(b)) => Some(match binary.operator {
            BinaryOperator::LessThan => a < b,
            BinaryOperator::LessEqualThan => a <= b,
            BinaryOperator::GreaterThan => a > b,
            _ => a >= b,
          }),
          _ => None,
        },
        _ => None,
      },
      BinaryOperator::Instanceof => None,
      BinaryOperator::Addition => {
        return match (left, right) {
          (Value::Lit(Lit::Str(a)), Value::Lit(Lit::Str(b))) => {
            Value::Lit(Lit::Str(CompactStr::new(&format!("{a}{b}"))))
          }
          (Value::Lit(a), Value::Lit(b))
            if !matches!(a, Lit::Str(_)) && !matches!(b, Lit::Str(_)) =>
          {
            match (a.to_number(), b.to_number()) {
              (Some(a), Some(b)) => Value::Lit(Lit::Number(a + b)),
              _ => Value::PRIM,
            }
          }
          // The sum of two such primitives is a number or a string.
          (left, right) if left.is_primitive() && right.is_primitive() => Value::PRIM,
          _ => Value::UNKNOWN,
        };
      }
      operator => {
        // The other operators convert both operands to numbers. Only a BigInt or an object can
        // make the result something other than a number.
        if !left.is_primitive() || !right.is_primitive() {
          return Value::UNKNOWN;
        }
        let (Value::Lit(a), Value::Lit(b)) = (&left, &right) else {
          return Value::PRIM;
        };
        return match (a.to_number(), b.to_number()) {
          (Some(a), Some(b)) => {
            number_op(operator, a, b).map_or(Value::PRIM, |value| Value::Lit(Lit::Number(value)))
          }
          _ => Value::PRIM,
        };
      }
    };
    // These operators always give a boolean.
    bool_value.map_or(Value::PRIM, |value| Value::Lit(Lit::Bool(value)))
  }

  fn logical_value(&mut self, logical: &'a LogicalExpression<'a>, site: Site) -> Value<'a> {
    let left = self.value(&logical.left, site);
    let left_decides = match logical.operator {
      LogicalOperator::And => left.truthy().map(|truthy| !truthy),
      LogicalOperator::Or => left.truthy(),
      LogicalOperator::Coalesce => left.nullish().map(|nullish| !nullish),
    };
    match left_decides {
      Some(true) => left,
      Some(false) => self.value(&logical.right, site),
      // The result is one of the two values. `&&` gives the left value only when it is falsy,
      // and `||` only when it is truthy.
      None => {
        let left = match (logical.operator, left) {
          (LogicalOperator::And, Value::Prim(_)) => Value::Prim(Truth::Falsy),
          (LogicalOperator::And, Value::Unknown(_)) => Value::Unknown(Truth::Falsy),
          (LogicalOperator::Or, Value::Prim(_)) => Value::Prim(Truth::Truthy),
          (LogicalOperator::Or, Value::Unknown(_)) => Value::Unknown(Truth::Truthy),
          (_, left) => left,
        };
        let mut acc = Some(left);
        join_value(&mut acc, self.value(&logical.right, site));
        acc.unwrap_or(Value::UNKNOWN)
      }
    }
  }

  fn conditional_value(&mut self, cond: &'a ConditionalExpression<'a>, site: Site) -> Value<'a> {
    match self.value(&cond.test, site).truthy() {
      Some(true) => self.value(&cond.consequent, site),
      Some(false) => self.value(&cond.alternate, site),
      // Equal alternatives give their value whatever the test is.
      None => {
        let mut acc = Some(self.value(&cond.consequent, site));
        join_value(&mut acc, self.value(&cond.alternate, site));
        acc.unwrap_or(Value::UNKNOWN)
      }
    }
  }
}

/// The result of an arithmetic, bitwise, or shift operator on two numbers, when Rust computes the
/// same number as JavaScript.
fn number_op(operator: BinaryOperator, a: f64, b: f64) -> Option<f64> {
  Some(match operator {
    BinaryOperator::Subtraction => a - b,
    BinaryOperator::Multiplication => a * b,
    BinaryOperator::Division => a / b,
    // Rust's remainder of floats is the truncating `fmod`, like JavaScript's.
    BinaryOperator::Remainder => a % b,
    BinaryOperator::Exponential => exponent(a, b)?,
    BinaryOperator::BitwiseAnd => f64::from(to_int32(a) & to_int32(b)),
    BinaryOperator::BitwiseOR => f64::from(to_int32(a) | to_int32(b)),
    BinaryOperator::BitwiseXOR => f64::from(to_int32(a) ^ to_int32(b)),
    BinaryOperator::ShiftLeft => f64::from(to_int32(a).wrapping_shl(to_uint32(b) & 31)),
    BinaryOperator::ShiftRight => f64::from(to_int32(a) >> (to_uint32(b) & 31)),
    BinaryOperator::ShiftRightZeroFill => f64::from(to_uint32(a) >> (to_uint32(b) & 31)),
    _ => return None,
  })
}

/// `a ** b`, only where the result is exact. A general power can differ from the engine in the
/// last bit.
#[expect(clippy::cast_possible_truncation, clippy::cast_sign_loss, clippy::float_cmp)]
fn exponent(a: f64, b: f64) -> Option<f64> {
  const SAFE: f64 = 9_007_199_254_740_992.0;
  if b.is_nan() {
    return Some(f64::NAN);
  }
  if b == 0.0 {
    return Some(1.0);
  }
  if a.is_nan() || (a.abs() == 1.0 && b.is_infinite()) {
    return Some(f64::NAN);
  }
  if a.fract() != 0.0 || b.fract() != 0.0 || b < 0.0 || b > 64.0 || a.abs() >= SAFE {
    return None;
  }
  let mut result = 1.0_f64;
  for _ in 0..(b as u32) {
    result *= a;
    if result.abs() >= SAFE {
      return None;
    }
  }
  Some(result)
}

/// The `ToInt32` conversion.
#[expect(clippy::cast_possible_truncation, clippy::cast_sign_loss, clippy::cast_possible_wrap)]
fn to_int32(value: f64) -> i32 {
  const TWO_32: f64 = 4_294_967_296.0;
  if !value.is_finite() {
    return 0;
  }
  let int = value.trunc() % TWO_32;
  let int = if int < 0.0 { int + TWO_32 } else { int };
  int as u32 as i32
}

#[expect(clippy::cast_sign_loss)]
fn to_uint32(value: f64) -> u32 {
  to_int32(value) as u32
}

fn merge_value<'a>(acc: &mut Option<Value<'a>>, value: Value<'a>) {
  match acc {
    None => *acc = Some(value),
    Some(prev) => {
      if !prev.same(&value) {
        *acc = Some(if prev.is_primitive() && value.is_primitive() {
          Value::PRIM
        } else {
          Value::UNKNOWN
        });
      }
    }
  }
}
