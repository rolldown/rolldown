//! Calls of builtin methods on values that the analysis knows: array literals, primitives,
//! object literals, regular expression literals, some methods of `Object`, and `new` of typed
//! arrays and of `ArrayBuffer`. Like rollup, the analysis assumes that no code changes the
//! builtins. See internal-docs/advanced-tree-shaking/design.md.

use std::iter::Peekable;

use oxc::{
  allocator::Allocator,
  ast::ast::{
    Argument, ArrayExpressionElement, CallExpression, Expression, NewExpression, ObjectMethodKind,
    ObjectProperty, ObjectPropertyKind,
  },
  regular_expression::{LiteralParser, Options},
};
use oxc_ecmascript::StringToNumber;
use oxc_str::CompactStr;
use rolldown_common::{ModuleIdx, SymbolRef};

use super::{
  Analyzer,
  classes::Ctor,
  collect,
  effects::Cx,
  env::Site,
  facts::CallArgs,
  value::{
    ArrValue, ClassValue, FnValue, Lit, MAX_DEPTH, ObjValue, PatternPath, Proto, RegExpValue,
    Resolved, Slot, Value, array_index, is_proto_setter, method_fn, pattern_path,
  },
};

/// Array methods that read the elements and convert their other arguments to numbers, with the
/// number of arguments that each one reads.
const ARRAY_READ_METHODS: [(&str, usize); 5] =
  [("at", 1), ("includes", 2), ("indexOf", 2), ("lastIndexOf", 2), ("slice", 2)];
/// Array methods that call their first argument for each element. They use only the truth
/// value of what the callback returns, or they store it.
const ARRAY_CALLBACK_METHODS: [&str; 9] =
  ["every", "filter", "find", "findIndex", "findLast", "findLastIndex", "forEach", "map", "some"];
/// Array methods that create a new array from the `constructor` of the array.
const ARRAY_SPECIES_METHODS: [&str; 7] =
  ["concat", "filter", "flat", "flatMap", "map", "slice", "splice"];
/// Array methods that change the array and store their arguments.
const ARRAY_MUTATING_METHODS: [&str; 5] = ["pop", "push", "reverse", "shift", "unshift"];
/// Array methods that change the array, but only move or remove elements.
const ARRAY_REORDER_METHODS: [&str; 5] = ["copyWithin", "pop", "reverse", "shift", "sort"];
/// String methods that cannot throw and run no user code when the arguments that they read are
/// primitives, with the number of arguments that each one reads. A method ignores the arguments
/// after them. `string_method_ok` checks the other methods, which can throw a `RangeError` or
/// compile their argument as a regular expression.
const STRING_METHODS: [(&str, usize); 25] = [
  ("at", 1),
  ("charAt", 1),
  ("charCodeAt", 1),
  ("codePointAt", 1),
  ("concat", usize::MAX),
  ("endsWith", 2),
  ("includes", 2),
  ("indexOf", 2),
  ("isWellFormed", 0),
  ("lastIndexOf", 2),
  ("replace", 2),
  ("replaceAll", 2),
  ("slice", 2),
  ("split", 2),
  ("startsWith", 2),
  ("substr", 2),
  ("substring", 2),
  ("toLowerCase", 0),
  ("toString", 0),
  ("toUpperCase", 0),
  ("toWellFormed", 0),
  ("trim", 0),
  ("trimEnd", 0),
  ("trimStart", 0),
  ("valueOf", 0),
];
/// Methods of `Object.prototype` that convert their argument to a property key at most, with
/// the number of arguments that each one reads.
const OBJECT_METHODS: [(&str, usize); 4] =
  [("hasOwnProperty", 1), ("isPrototypeOf", 1), ("propertyIsEnumerable", 1), ("valueOf", 0)];
/// Methods of a regular expression that run no user code when the arguments that they read are
/// primitives, with the number of arguments that each one reads.
const REGEXP_METHODS: [(&str, usize); 3] = [("exec", 1), ("test", 1), ("toString", 0)];
/// Typed array constructors, with the size of an element in bytes, and whether the elements
/// convert with `ToBigInt`, which throws for a number, in place of `ToNumber`.
const TYPED_ARRAYS: [(&str, u32, bool); 11] = [
  ("BigInt64Array", 8, true),
  ("BigUint64Array", 8, true),
  ("Float32Array", 4, false),
  ("Float64Array", 8, false),
  ("Int16Array", 2, false),
  ("Int32Array", 4, false),
  ("Int8Array", 1, false),
  ("Uint16Array", 2, false),
  ("Uint32Array", 4, false),
  ("Uint8Array", 1, false),
  ("Uint8ClampedArray", 1, false),
];
/// The options that `Intl.Collator` reads, which `localeCompare` creates.
const COLLATOR_OPTIONS: [(&str, OptionValues); 7] = [
  ("caseFirst", OptionValues::OneOf(&["upper", "lower", "false"])),
  ("collation", OptionValues::Type),
  ("ignorePunctuation", OptionValues::Bool),
  ("localeMatcher", OptionValues::OneOf(&["lookup", "best fit"])),
  ("numeric", OptionValues::Bool),
  ("sensitivity", OptionValues::OneOf(&["base", "accent", "case", "variant"])),
  ("usage", OptionValues::OneOf(&["sort", "search"])),
];
/// The fields of a property descriptor, which `ToPropertyDescriptor` reads.
pub const DESCRIPTOR_FIELDS: [&str; 6] =
  ["configurable", "enumerable", "get", "set", "value", "writable"];
/// Global constructors that every engine has. They are callable, so a descriptor can use them as
/// `get` or `set`.
const CALLABLE_GLOBALS: [&str; 10] = [
  "Array", "Boolean", "Date", "Error", "Function", "Number", "Object", "RegExp", "String", "Symbol",
];
/// The longest string that every engine can create. A longer result throws a `RangeError`.
const MAX_STRING_LENGTH: f64 = 268_435_440.0;
/// The longest typed array, and the longest `ArrayBuffer` in bytes, that `new` creates without a
/// check of memory.
const MAX_BUFFER_LENGTH: f64 = 1_048_576.0;
/// The largest integer that `ToIndex` accepts.
const MAX_INDEX: f64 = 9_007_199_254_740_991.0;

/// The values that an option of `Intl` accepts.
enum OptionValues {
  /// The option converts to a boolean, which never throws.
  Bool,
  /// The option converts to one of these strings, or the constructor throws a `RangeError`.
  OneOf(&'static [&'static str]),
  /// The option converts to a string that the `type` rule of UTS 35 accepts.
  Type,
}

/// What a `new` of a builtin constructor creates.
#[derive(Clone, Copy)]
enum Buffer {
  /// An `ArrayBuffer`.
  Bytes,
  /// A typed array: the size of an element in bytes, and whether the elements are BigInts.
  Typed { size: u32, bigint: bool },
}

/// The kind of a new object that `Object.defineProperty` or `Object.defineProperties` defines
/// properties on. The object is extensible, so a definition of a new key cannot throw, and a
/// definition of a configurable property cannot throw either.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum DefineTarget {
  /// An object literal. Each own property is configurable.
  Object,
  /// An array literal. `length` is not configurable.
  Array,
  /// A function or a class. `prototype` of an ordinary function, a generator, or a class is not
  /// configurable, and V8 gives a function that is not strict `arguments` and `caller` properties
  /// that are not configurable.
  Function,
}

impl DefineTarget {
  /// Whether a definition of the own property `key` on the new object can throw.
  pub fn is_restricted(self, key: &str) -> bool {
    match self {
      DefineTarget::Object => false,
      DefineTarget::Array => key == "length",
      DefineTarget::Function => matches!(key, "prototype" | "arguments" | "caller"),
    }
  }
}

/// A builtin object that the analysis knows. Like rollup, the analysis assumes that no code
/// replaces it or defines a getter with an effect on it.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum BuiltinObject {
  /// The global object.
  Global,
  /// A builtin constructor or namespace of ES2015, like `Array` or `Math`.
  Builtin,
}

impl BuiltinObject {
  /// Builtin constructors inherit throwing accessors from `Function.prototype`.
  pub fn can_read(self, key: &str) -> bool {
    self == Self::Global || !matches!(key, "caller" | "arguments")
  }
}

/// The builtin object with the global name `name`. Each engine has the builtin constructors and
/// namespaces of ES2015 as properties of the global object, so `globalThis.Array` gives the
/// builtin too. A later builtin can be missing, and then `globalThis.X.key` throws. `window` and
/// `self` name the global object only in some hosts. Like oxc, the analysis assumes that a global
/// reference to them (`global_ref`) finds it, but a property of the global object with such a
/// name can be missing. Oxc gives a read of `global` an effect, so `global` is not here.
fn builtin_object_named(name: &str, global_ref: bool) -> Option<BuiltinObject> {
  match name {
    "globalThis" => Some(BuiltinObject::Global),
    "self" | "window" if global_ref => Some(BuiltinObject::Global),
    "Array" | "ArrayBuffer" | "Boolean" | "DataView" | "Date" | "Error" | "EvalError"
    | "Float32Array" | "Float64Array" | "Function" | "Int16Array" | "Int32Array" | "Int8Array"
    | "JSON" | "Map" | "Math" | "Number" | "Object" | "Promise" | "Proxy" | "RangeError"
    | "ReferenceError" | "Reflect" | "RegExp" | "Set" | "String" | "Symbol" | "SyntaxError"
    | "TypeError" | "URIError" | "Uint16Array" | "Uint32Array" | "Uint8Array"
    | "Uint8ClampedArray" | "WeakMap" | "WeakSet" => Some(BuiltinObject::Builtin),
    _ => None,
  }
}

/// The number of arguments that `method` reads, when the table lists it.
fn arity(methods: &[(&str, usize)], method: &str) -> Option<usize> {
  methods.iter().find(|(name, _)| *name == method).map(|(_, arity)| *arity)
}

impl<'a> Analyzer<'_, 'a> {
  /// A well-known symbol is safe to convert to a property key. A newer key
  /// can be missing on older engines, so don't fold its value to a symbol.
  pub fn is_symbol_property(&self, expr: &Expression<'a>, module: ModuleIdx) -> bool {
    let Expression::StaticMemberExpression(member) = expr.without_parentheses() else {
      return false;
    };
    matches!(member.object.without_parentheses(), Expression::Identifier(id)
      if id.name == "Symbol" && matches!(self.resolve(module, id), Resolved::Global))
      && matches!(
        member.property.name.as_str(),
        "asyncDispose"
          | "asyncIterator"
          | "dispose"
          | "hasInstance"
          | "isConcatSpreadable"
          | "iterator"
          | "match"
          | "matchAll"
          | "replace"
          | "search"
          | "species"
          | "split"
          | "toPrimitive"
          | "toStringTag"
          | "unscopables"
      )
  }

  /// The effects of a call of a builtin method of a known value, apart from the effects of the
  /// callee expression and the arguments themselves. `None` when the call is not such a call.
  pub fn builtin_call_effects(&mut self, call: &'a CallExpression<'a>, cx: Cx<'a>) -> Option<bool> {
    if self.is_global_symbol_call(call, cx.site.module) {
      // The description, or the key of `Symbol.for`, converts to a string.
      return Some(!self.primitive_args_in(call, 0, 1, cx));
    }
    if let Some(method) = self.object_method(&call.callee, cx.site) {
      return match method.as_str() {
        "freeze" => self.freeze_effects(call, cx),
        "defineProperty" => self.define_property_effects(call, false, cx),
        "defineProperties" => self.define_property_effects(call, true, cx),
        "entries" | "values" => self.own_values_effects(call, cx),
        _ => None,
      };
    }
    let member = call.callee.without_parentheses().as_member_expression()?;
    let method = self.member_key(member, cx.site)?;
    let method = method.as_str();
    let object = member.object().without_parentheses();
    if let Expression::RegExpLiteral(_) = object {
      // Each evaluation of the literal creates a new object.
      let arity = arity(&REGEXP_METHODS, method)?;
      return self.primitive_args_in(call, 0, arity, cx).then_some(false);
    }
    match self.value(object, cx.site) {
      Value::Lit(Lit::Str(string)) => {
        let ok = match arity(&STRING_METHODS, method) {
          Some(arity) => self.primitive_args_in(call, 0, arity, cx),
          None => self.string_method_ok(call, &string, method, cx),
        };
        ok.then_some(false)
      }
      Value::Lit(Lit::Number(_)) => self.number_method_ok(call, method, cx).then_some(false),
      Value::Lit(Lit::Bool(_)) => (matches!(method, "toString" | "valueOf")).then_some(false),
      Value::Array(arr) if !self.is_array_escaped(&arr) => {
        self.array_call_effects(call, arr, method, cx)
      }
      Value::Object(obj) if !self.is_object_escaped(&obj) => {
        let arity = arity(&OBJECT_METHODS, method)?;
        let inherited = !self.is_key_deopted(&obj, method)
          && matches!(self.own_slot(&obj, method), Slot::Missing)
          && matches!(self.proto_of(&obj), Proto::Default);
        (inherited && self.primitive_args_in(call, 0, arity, cx)).then_some(false)
      }
      Value::RegExp(re) if !self.is_regexp_escaped(&re) => {
        let arity = arity(&REGEXP_METHODS, method)?;
        self.primitive_args_in(call, 0, arity, cx).then(|| {
          matches!(method, "exec" | "test")
            && re.writes_last_index()
            && self.regexp_write_effects(&re)
        })
      }
      _ => None,
    }
  }

  fn array_call_effects(
    &mut self,
    call: &'a CallExpression<'a>,
    arr: ArrValue<'a>,
    method: &str,
    cx: Cx<'a>,
  ) -> Option<bool> {
    let object = call.callee.without_parentheses().as_member_expression()?.object();
    let mutating = ARRAY_MUTATING_METHODS.contains(&method)
      || matches!(method, "copyWithin" | "fill" | "sort" | "splice");
    if mutating {
      // The call changes the length and the elements, unless it throws first. `splice` stores
      // the arguments after the first two.
      if ARRAY_REORDER_METHODS.contains(&method)
        || (method == "splice" && call.arguments.len() <= 2)
      {
        self.deopt_array_reorder(object, cx);
      } else {
        let stored = match method {
          "fill" => call.arguments.get(..1),
          "splice" => call.arguments.get(2..),
          _ => Some(call.arguments.as_slice()),
        };
        self.deopt_array_store(object, call, stored, cx);
      }
    }
    // A write can replace the method, or set `constructor`, which decides the class of the new
    // array.
    if self.is_array_key_written(&arr, method)
      || (ARRAY_SPECIES_METHODS.contains(&method) && self.is_array_key_written(&arr, "constructor"))
      || call.arguments.iter().any(|arg| matches!(arg, Argument::SpreadElement(_)))
    {
      return None;
    }
    let ok = match method {
      m if ARRAY_MUTATING_METHODS.contains(&m) => true,
      // These methods convert the arguments at the given positions to numbers.
      "copyWithin" => self.primitive_args_in(call, 0, 3, cx),
      "fill" => self.primitive_args_in(call, 1, 3, cx),
      "splice" => self.primitive_args_in(call, 0, 2, cx),
      "sort" => match self.callback(call, cx) {
        // The default comparison converts the elements to strings.
        Ok(None) => self.each_element(&arr, &mut |an, value| !an.conversion_effects(&value, false)),
        // The sort converts what the comparator returns to a number.
        Ok(Some(func)) => {
          self.record_args(&func, call.node_id(), CallArgs::Compare { arr }, cx.site);
          if self.function_call_effects(func) {
            return Some(true);
          }
          let returned = self.return_value(func);
          !self.conversion_effects(&returned, true)
        }
        Err(()) => false,
      },
      _ => return self.array_read_call_effects(call, arr, method, cx),
    };
    ok.then(|| self.array_write_effects(&arr))
  }

  /// The effects of a call of an array method that does not change the array.
  fn array_read_call_effects(
    &mut self,
    call: &'a CallExpression<'a>,
    arr: ArrValue<'a>,
    method: &str,
    cx: Cx<'a>,
  ) -> Option<bool> {
    match method {
      // The separator converts to a string, and so does each element that is not `undefined`
      // or `null`.
      "join" => {
        let ok = self.primitive_args_in(call, 0, 1, cx)
          && self.each_element(&arr, &mut |an, value| !an.conversion_effects(&value, false));
        ok.then_some(false)
      }
      // A primitive is appended, and an array literal gives its elements. An object literal is
      // appended, unless it defines `Symbol.isConcatSpreadable`. Like rollup, the analysis
      // assumes that no code adds that key to `Object.prototype`.
      "concat" => call
        .arguments
        .iter()
        .all(|arg| match self.value(arg.to_expression(), cx.site) {
          Value::Array(arg) => !self.is_array_escaped(&arg),
          Value::Object(obj) => {
            !self.is_object_escaped(&obj)
              && matches!(self.proto_of(&obj), Proto::Default | Proto::Null)
              && !self.has_unknown_keys(&obj)
          }
          value => value.is_primitive(),
        })
        .then_some(false),
      // The depth converts with `ToIntegerOrInfinity`. A depth below one only copies the
      // elements.
      "flat" => {
        let depth = match call.arguments.first().map(|arg| self.value(arg.to_expression(), cx.site))
        {
          None | Some(Value::Lit(Lit::Undefined)) => 1.0,
          Some(depth) => integer_arg(&depth)?,
        };
        (depth < 1.0 || self.elements_flattenable(&arr, depth)).then_some(false)
      }
      "reduce" | "reduceRight" => {
        let func = self.callback(call, cx).ok()??;
        let initial = call.arguments.get(1).map(Argument::to_expression);
        // Without a start value, an array with no element throws.
        if initial.is_none() && !self.has_element(&arr) {
          return None;
        }
        self.record_args(
          &func,
          call.node_id(),
          CallArgs::Reduce { arr, initial, callback: func },
          cx.site,
        );
        Some(self.function_call_effects(func))
      }
      "flatMap" => {
        let func = self.callback(call, cx).ok()??;
        self.record_args(&func, call.node_id(), CallArgs::Each { arr }, cx.site);
        // The flattening reads the elements of a returned array.
        if self.function_call_effects(func) {
          return Some(true);
        }
        let returned = self.return_value(func);
        Some(!self.is_flattenable(&returned, 1.0))
      }
      m if ARRAY_CALLBACK_METHODS.contains(&m) => {
        let func = self.callback(call, cx).ok()??;
        self.record_args(&func, call.node_id(), CallArgs::Each { arr }, cx.site);
        Some(self.function_call_effects(func))
      }
      m => {
        let arity = arity(&ARRAY_READ_METHODS, m)?;
        // `includes`, `indexOf`, and `lastIndexOf` compare their first argument without a
        // conversion.
        let start = usize::from(matches!(m, "includes" | "indexOf" | "lastIndexOf"));
        self.primitive_args_in(call, start, arity, cx).then_some(false)
      }
    }
  }

  /// Whether a visited write can have set the property `key` of the arrays of the literal. A
  /// write of an index or of `length` changes only the elements, and a write with an unknown key
  /// makes the arrays escape.
  fn is_array_key_written(&self, arr: &ArrValue<'a>, key: &str) -> bool {
    self.state.entity(arr.key()).is_some_and(|entity| entity.deopted_keys.contains(key))
  }

  /// The function in the first argument. `Ok(None)` when the argument is absent or
  /// `undefined`, and `Err` when it is another value.
  fn callback(
    &mut self,
    call: &'a CallExpression<'a>,
    cx: Cx<'a>,
  ) -> Result<Option<FnValue<'a>>, ()> {
    match call.arguments.first().map(|arg| self.value(arg.to_expression(), cx.site)) {
      None | Some(Value::Lit(Lit::Undefined)) => Ok(None),
      Some(Value::Function(func)) => Ok(Some(func)),
      _ => Err(()),
    }
  }

  /// Whether the arrays of the literal have an element that is not a hole.
  fn has_element(&self, arr: &ArrValue<'a>) -> bool {
    self.is_array_shape_known(arr)
      && arr
        .node
        .elements
        .iter()
        .any(|element| !matches!(element, ArrayExpressionElement::Elision(_)))
  }

  /// Whether flattening each element of the arrays of the literal `depth` levels runs no user
  /// code.
  fn elements_flattenable(&mut self, arr: &ArrValue<'a>, depth: f64) -> bool {
    self.each_element(arr, &mut |an, value| an.is_flattenable(&value, depth))
  }

  /// Whether flattening `value` `depth` levels runs no user code. An array literal gives its
  /// elements, which flatten one level less, and another value that the analysis knows is not
  /// an array, so it stays.
  fn is_flattenable(&mut self, value: &Value<'a>, depth: f64) -> bool {
    match value {
      Value::Unknown(_) => false,
      Value::Array(arr) => {
        if self.is_array_escaped(arr) {
          return false;
        }
        if depth <= 1.0 {
          return true;
        }
        if self.state.depth >= MAX_DEPTH {
          return false;
        }
        self.state.depth += 1;
        let flattenable = self.elements_flattenable(arr, depth - 1.0);
        self.state.depth -= 1;
        flattenable
      }
      _ => true,
    }
  }

  /// Whether converting `value` to a number (`number`) or to a string can run code with effects
  /// or throw.
  pub fn conversion_effects(&mut self, value: &Value<'a>, number: bool) -> bool {
    match value {
      Value::Lit(_) | Value::Prim(_) => false,
      Value::Object(obj) => self.object_conversion_effects(obj, number),
      _ => true,
    }
  }

  /// Whether converting an object literal to a primitive can run code with effects or throw.
  /// `OrdinaryToPrimitive` calls `valueOf` and then `toString` for a number, and the other order
  /// for a string, until one returns a primitive. `Object.prototype.toString` returns a string,
  /// and `Object.prototype.valueOf` returns the object. Like rollup, the analysis assumes that no
  /// code adds `Symbol.toPrimitive` to `Object.prototype`.
  fn object_conversion_effects(&mut self, obj: &ObjValue<'a>, number: bool) -> bool {
    if self.is_object_escaped(obj)
      || !matches!(self.proto_of(obj), Proto::Default)
      || self.has_unknown_keys(obj)
    {
      return true;
    }
    let methods = if number { ["valueOf", "toString"] } else { ["toString", "valueOf"] };
    for method in methods {
      if self.is_key_deopted(obj, method) {
        return true;
      }
      let value = match self.own_slot(obj, method) {
        Slot::Missing if method == "toString" => return false,
        Slot::Missing => continue,
        Slot::Data(prop) => self.init_value(&prop.value, obj.site, obj.holder),
        Slot::Method(method) => Value::Function(method_fn(obj, method)),
        Slot::Accessor { .. } | Slot::Unknown => return true,
      };
      let Value::Function(func) = value else {
        // The conversion skips a value that is not a function.
        if value.is_primitive() || matches!(value, Value::Object(_) | Value::Array(_)) {
          continue;
        }
        return true;
      };
      if self.function_call_effects(func) {
        return true;
      }
      match self.return_value(func) {
        Value::Lit(_) | Value::Prim(_) => return false,
        // The conversion goes to the next method.
        Value::Object(_)
        | Value::Array(_)
        | Value::RegExp(_)
        | Value::Function(_)
        | Value::Class(_)
        | Value::Namespace(_) => {}
        Value::Symbol | Value::Unknown(_) => return true,
      }
    }
    // No method returns a primitive, so the conversion throws a `TypeError`.
    true
  }

  /// The method of the global `Object` that `callee` reads: `Object.m`, or a binding of it, like
  /// `const define = Object.defineProperty` or `const { defineProperty } = Object`. The methods
  /// that the analysis models do not read `this`.
  fn object_method(&mut self, callee: &'a Expression<'a>, site: Site) -> Option<CompactStr> {
    let Expression::Identifier(ident) = callee.without_parentheses() else {
      return self.object_member_key(callee, site);
    };
    let init = self.ident_init(ident, site)?;
    let Some(pattern) = init.pattern else {
      return self.object_member_key(init.init, init.site);
    };
    if !self.is_global_object(init.init, init.site.module) {
      return None;
    }
    match pattern_path(pattern, init.symbol_id) {
      PatternPath::Keys(keys) if keys.len() == 1 => keys.into_iter().next(),
      _ => None,
    }
  }

  /// The key of `expr` when it reads a property of the global `Object`.
  fn object_member_key(&mut self, expr: &'a Expression<'a>, site: Site) -> Option<CompactStr> {
    let member = expr.without_parentheses().as_member_expression()?;
    if !self.is_global_object(member.object(), site.module) {
      return None;
    }
    self.member_key(member, site)
  }

  fn is_global_object(&self, expr: &Expression<'a>, module: ModuleIdx) -> bool {
    matches!(
      expr.without_parentheses(),
      Expression::Identifier(ident)
        if ident.name == "Object" && matches!(self.resolve(module, ident), Resolved::Global)
    )
  }

  /// The builtin object that `expr` gives: a global reference to it, the property of the global
  /// object that holds it, like `globalThis.Array`, or a binding of one of these.
  pub fn builtin_object(&mut self, expr: &'a Expression<'a>, site: Site) -> Option<BuiltinObject> {
    match expr.without_parentheses() {
      Expression::Identifier(ident) => {
        if matches!(self.resolve(site.module, ident), Resolved::Global) {
          return builtin_object_named(&ident.name, true);
        }
        if self.state.depth >= MAX_DEPTH {
          return None;
        }
        let init = self.ident_init(ident, site)?;
        if init.pattern.is_some() {
          return None;
        }
        self.state.depth += 1;
        let object = self.builtin_object(init.init, init.site);
        self.state.depth -= 1;
        object
      }
      Expression::StaticMemberExpression(member) => {
        if member.property.name == "prototype" && self.is_global_object(&member.object, site.module)
        {
          return Some(BuiltinObject::Builtin);
        }
        if self.builtin_object(&member.object, site)? != BuiltinObject::Global {
          return None;
        }
        builtin_object_named(&member.property.name, false)
      }
      _ => None,
    }
  }

  /// `Object.freeze(o)` makes each later write to `o` throw. A frozen object makes such writes
  /// effects, so the call has an effect only when included code can write the object. A literal
  /// in the argument position has no other reference. The method ignores the other arguments.
  fn freeze_effects(&mut self, call: &'a CallExpression<'a>, cx: Cx<'a>) -> Option<bool> {
    if call.arguments.iter().any(|arg| matches!(arg, Argument::SpreadElement(_))) {
      return None;
    }
    let arg = call.arguments.first()?.to_expression();
    if matches!(
      arg.without_parentheses(),
      Expression::ArrayExpression(_)
        | Expression::FunctionExpression(_)
        | Expression::ArrowFunctionExpression(_)
        | Expression::RegExpLiteral(_)
    ) {
      return Some(false);
    }
    match self.value(arg, cx.site) {
      Value::Lit(_) | Value::Prim(_) => Some(false),
      Value::Object(obj) if !self.is_object_escaped(&obj) => {
        let included = match obj.holder {
          Some(holder) => self.state.is_included(holder),
          None if matches!(arg.without_parentheses(), Expression::ObjectExpression(_)) => false,
          None => return None,
        };
        self.state.freeze_entity(obj.key());
        Some(included)
      }
      // A frozen array makes each change of it an effect, like a frozen object.
      Value::Array(arr) if !self.is_array_escaped(&arr) => {
        let holder = arr.holder?;
        self.state.freeze_entity(arr.key());
        Some(self.state.is_included(holder))
      }
      // A frozen function makes each write to it an effect, and the write then reads the
      // binding. So only included code that reads the function can see that it is frozen.
      Value::Function(func) if !self.is_fn_escaped(func.module, func.node) => {
        let holder = func.holder?;
        self.state.freeze_entity(func.key());
        Some(self.is_holder_read(holder))
      }
      // The same holds for a class.
      Value::Class(class) if !self.is_class_escaped(&class) => {
        let holder = class.holder?;
        self.state.freeze_entity(class.key());
        Some(self.is_holder_read(holder))
      }
      _ => None,
    }
  }

  /// `Object.defineProperty(o, key, descriptor)` and `Object.defineProperties(o, descriptors)`
  /// define properties of `o` and return `o`. A new object in the argument position has no other
  /// reference and is extensible, so a definition on it throws only for a key of
  /// `DefineTarget::is_restricted`. A definition on another object can throw, for example on a
  /// frozen object. So the call has no effect when the target is such a new object or a binding
  /// of `collect::held_definitions`, each key converts without user code, and each descriptor
  /// passes `descriptor_object_ok`. The methods ignore the other arguments.
  fn define_property_effects(
    &mut self,
    call: &'a CallExpression<'a>,
    many: bool,
    cx: Cx<'a>,
  ) -> Option<bool> {
    let args = call.arguments.as_slice();
    if args.iter().any(|arg| matches!(arg, Argument::SpreadElement(_))) {
      return None;
    }
    let target = match args.first()?.to_expression().without_parentheses() {
      Expression::ObjectExpression(_) => DefineTarget::Object,
      Expression::ArrayExpression(_) => DefineTarget::Array,
      Expression::FunctionExpression(_) | Expression::ArrowFunctionExpression(_) => {
        DefineTarget::Function
      }
      // Code of the class can reach the class and freeze it.
      Expression::ClassExpression(class)
        if !self.is_class_escaped(&ClassValue { site: cx.site, node: class, holder: None }) =>
      {
        DefineTarget::Function
      }
      // `collect::held_definitions` checks the keys.
      Expression::Identifier(_) if self.is_held_definition(call, cx.site.module) => {
        DefineTarget::Object
      }
      // A class creates its own extensible prototype with configurable
      // properties. Repeated definitions (including in a loop) are safe only
      // if they leave the property configurable. Any other use that can
      // change this includes the class and makes us keep the definitions.
      expr if !many => {
        let Ctor::Class(class) = self.prototype_owner(expr, cx.site)? else { return None };
        if self.is_class_escaped(&class) || self.state.is_included(class.holder?) {
          return None;
        }
        let Value::Object(desc) = self.value(args.get(2)?.to_expression(), cx.site) else {
          return None;
        };
        let Slot::Data(configurable) = self.own_slot(&desc, "configurable") else { return None };
        if self.value(&configurable.value, desc.site).truthy() != Some(true)
          || !self.descriptor_object_ok(&desc)
          || !self.define_key_ok(args.get(1)?.to_expression(), DefineTarget::Object, cx)
        {
          return None;
        }
        // Even a removed definition can install an accessor reached by `new`.
        self.state.deopt_entity_key(class.key(), Some("prototype"));
        return Some(false);
      }
      _ => return None,
    };
    let ok = if many {
      self.descriptor_map_ok(args.get(1)?.to_expression(), target, cx)
    } else {
      self.define_key_ok(args.get(1)?.to_expression(), target, cx)
        && self.descriptor_ok(args.get(2)?.to_expression(), cx)
    };
    ok.then_some(false)
  }

  /// Whether `ToPropertyKey` of `key` runs no user code and gives a key whose definition on
  /// `target` cannot throw.
  fn define_key_ok(&mut self, key: &'a Expression<'a>, target: DefineTarget, cx: Cx<'a>) -> bool {
    // A BigInt converts to its decimal digits.
    if let Expression::BigIntLiteral(_) = key.without_parentheses() {
      return true;
    }
    match self.value(key, cx.site) {
      Value::Lit(Lit::Str(key)) => !target.is_restricted(&key),
      // Only a string can be a key of `DefineTarget::is_restricted`.
      Value::Lit(_) | Value::Symbol => true,
      value @ (Value::Prim(_) | Value::Object(_)) => {
        target == DefineTarget::Object && !self.conversion_effects(&value, false)
      }
      _ => false,
    }
  }

  /// Whether `ObjectDefineProperties` with the descriptors `map` runs no user code and does not
  /// throw on `target`. The function reads each own enumerable property of the map, so the map
  /// must be an object literal with no spread and no getter, and no visited write can have added
  /// a property to it. Each value must pass `descriptor_object_ok`. The map converted its keys
  /// when the literal ran, and a symbol is never a key of `DefineTarget::is_restricted`.
  fn descriptor_map_ok(
    &mut self,
    map: &'a Expression<'a>,
    target: DefineTarget,
    cx: Cx<'a>,
  ) -> bool {
    let Value::Object(map) = self.value(map, cx.site) else {
      return false;
    };
    if self.is_object_reached(&map)
      || self
        .state
        .entity(map.key())
        .is_some_and(|entity| entity.all_keys_deopted || !entity.deopted_keys.is_empty())
    {
      return false;
    }
    map.node.properties.iter().all(|prop| {
      let ObjectPropertyKind::ObjectProperty(data) = prop else {
        return false;
      };
      // `__proto__: value` sets the prototype, which the function does not read.
      if is_proto_setter(prop) {
        return true;
      }
      let key_ok = target == DefineTarget::Object
        || match self.property_key(prop, map.site) {
          Some(key) => !target.is_restricted(&key),
          None => self.is_symbol_key(prop, map.site),
        };
      if !key_ok {
        return false;
      }
      let Value::Object(descriptor) = self.init_value(&data.value, map.site, map.holder) else {
        return false;
      };
      self.descriptor_object_ok(&descriptor)
    })
  }

  /// Whether `call` is in `collect::held_definitions` of its module: its target is a binding of
  /// an object literal that only such definitions and a later freeze reach. A direct `eval` can
  /// read each binding of the module.
  fn is_held_definition(&mut self, call: &CallExpression, module: ModuleIdx) -> bool {
    let Some(facts) = self.env.module(module) else {
      return false;
    };
    !facts.module.meta.has_eval()
      && self
        .state
        .syntax
        .held_definitions
        .entry(module)
        .or_insert_with(|| collect::held_definitions(facts.program, facts.scopes))
        .contains(&call.node_id())
  }

  /// Whether `ToPropertyDescriptor` of `descriptor` runs no user code and does not throw. See
  /// `descriptor_object_ok`.
  fn descriptor_ok(&mut self, descriptor: &'a Expression<'a>, cx: Cx<'a>) -> bool {
    match self.value(descriptor, cx.site) {
      Value::Object(obj) => self.descriptor_object_ok(&obj),
      _ => false,
    }
  }

  /// Whether `ToPropertyDescriptor` of the objects of the literal runs no user code and does not
  /// throw. Each read of the six fields must find an own data property or nothing: the literal
  /// has no spread, the last definition of each field is not a getter or a setter, the prototype
  /// is `Object.prototype` or `null`, and no visited write changed a field. Unknown code must not
  /// reach the objects. A method that reads `this` does not matter, because the function does not
  /// call it. The analysis assumes that no code adds the six fields to `Object.prototype`
  /// (principle 11 of internal-docs/advanced-tree-shaking/design.md). `get` and `set` must be
  /// callable or `undefined`, and a descriptor with `get` or `set` must not have `value` or
  /// `writable`. A symbol key is never a field.
  fn descriptor_object_ok(&mut self, obj: &ObjValue<'a>) -> bool {
    if self.is_object_reached(obj)
      || !matches!(self.proto_of(obj), Proto::Default | Proto::Null)
      || DESCRIPTOR_FIELDS.iter().any(|field| self.is_key_deopted(obj, field))
    {
      return false;
    }
    let mut seen = [false; DESCRIPTOR_FIELDS.len()];
    let (mut accessor, mut data) = (false, false);
    // The last definition of a field wins.
    for prop in obj.node.properties.iter().rev() {
      if is_proto_setter(prop) {
        continue;
      }
      let Some(key) = self.property_key(prop, obj.site) else {
        if self.is_symbol_key(prop, obj.site) {
          continue;
        }
        return false;
      };
      let Some(field) = DESCRIPTOR_FIELDS.iter().position(|field| *field == key) else {
        continue;
      };
      if std::mem::replace(&mut seen[field], true) {
        continue;
      }
      if matches!(prop, ObjectPropertyKind::MethodProperty(method) if method.kind != ObjectMethodKind::Method)
      {
        return false;
      }
      match DESCRIPTOR_FIELDS[field] {
        "get" | "set" => {
          accessor = true;
          // A method named `get` or `set` is already callable.
          if let ObjectPropertyKind::ObjectProperty(data) = prop
            && !self.is_accessor_fn(data, obj)
          {
            return false;
          }
        }
        "value" | "writable" => data = true,
        _ => {}
      }
    }
    !(accessor && data)
  }

  /// Whether the value of the `get` or `set` field `prop` is callable or `undefined`.
  fn is_accessor_fn(&mut self, prop: &'a ObjectProperty<'a>, obj: &ObjValue<'a>) -> bool {
    if let Expression::Identifier(ident) = prop.value.without_parentheses()
      && CALLABLE_GLOBALS.contains(&ident.name.as_str())
      && matches!(self.resolve(obj.site.module, ident), Resolved::Global)
    {
      return true;
    }
    matches!(
      self.init_value(&prop.value, obj.site, obj.holder),
      Value::Function(_) | Value::Class(_) | Value::Lit(Lit::Undefined)
    )
  }

  /// Whether the computed key of `prop` is a symbol, which differs from each string key.
  fn is_symbol_key(&mut self, prop: &'a ObjectPropertyKind<'a>, site: Site) -> bool {
    prop
      .key()
      .and_then(|key| key.as_expression())
      .is_some_and(|key| matches!(self.value(key, site), Value::Symbol))
  }

  /// Whether included code reads the binding `holder`: the inclusion engine included the
  /// top-level binding, or included code reads the local.
  fn is_holder_read(&self, holder: SymbolRef) -> bool {
    if self.env.symbols.is_declared_in_root_scope(holder) {
      self.state.is_included(holder)
    } else {
      self.state.used_locals.contains(&(holder.owner, holder.symbol))
    }
  }

  /// `Object.values(o)` and `Object.entries(o)` read each own enumerable property of `o`. Only
  /// a getter runs code, and `null` or `undefined` throws. Only `Object.defineProperty` can give
  /// a function or a regular expression an enumerable getter, and that makes the object escape.
  fn own_values_effects(&mut self, call: &'a CallExpression<'a>, cx: Cx<'a>) -> Option<bool> {
    let arg = call.arguments.first()?.as_expression()?;
    match self.value(arg, cx.site) {
      Value::Lit(Lit::Undefined | Lit::Null) => Some(true),
      Value::Lit(_) => Some(false),
      Value::Object(obj) if !self.is_object_escaped(&obj) => {
        Some(self.object_getter_at(&obj, None))
      }
      Value::Array(arr) if !self.is_array_escaped(&arr) => Some(false),
      Value::Function(func) if !self.is_fn_escaped(func.module, func.node) => Some(false),
      Value::RegExp(re) if !self.is_regexp_escaped(&re) => Some(false),
      _ => None,
    }
  }

  /// A numeric view created with a length owns its buffer. A view created
  /// with a buffer can affect other views even when nobody reads this one.
  /// BigInt arrays throw when assigned a number.
  pub fn is_unused_numeric_array(&mut self, object: &'a Expression<'a>, site: Site) -> bool {
    let Expression::Identifier(id) = object.without_parentheses() else { return false };
    let Some(init) = self.ident_init(id, site) else { return false };
    if init.pattern.is_some() || self.is_holder_read((init.site.module, init.symbol_id).into()) {
      return false;
    }
    let Expression::NewExpression(new) = init.init.without_parentheses() else { return false };
    matches!(new.arguments.as_slice(), [Argument::NumericLiteral(_)])
      && matches!(
        self.new_buffer(new, Cx::removal(init.site)),
        Some((Buffer::Typed { bigint: false, .. }, _))
      )
  }

  /// The effects of a builtin constructor after checking the arguments.
  pub fn builtin_new_effects(&mut self, new: &'a NewExpression<'a>, cx: Cx<'a>) -> Option<bool> {
    let Expression::Identifier(ident) = new.callee.without_parentheses() else {
      return None;
    };
    let name = ident.name.as_str();
    // These methods create a fresh ordinary array. Set iterates it without
    // converting its elements. The argument check covers getters and throws.
    if name == "Set"
      && !self.env.property_reads_always
      && matches!(self.resolve(cx.site.module, ident), Resolved::Global)
      && let [Argument::CallExpression(call)] = new.arguments.as_slice()
      && !call.optional
      && matches!(
        self.object_method(&call.callee, cx.site).as_deref(),
        Some("values" | "entries" | "keys")
      )
    {
      return Some(false);
    }
    // Decide each typed array here because oxc treats a length out of range as pure.
    if !(name == "ArrayBuffer" || TYPED_ARRAYS.iter().any(|(typed, ..)| *typed == name))
      || !matches!(self.resolve(cx.site.module, ident), Resolved::Global)
    {
      return None;
    }
    Some(self.new_buffer(new, cx).is_none())
  }

  /// What `new` of `ArrayBuffer` or of a typed array creates, and its length: in bytes for an
  /// `ArrayBuffer`, and in elements for a typed array. `None` when the `new` can throw or run
  /// user code, or when the callee is another value.
  fn new_buffer(&mut self, new: &'a NewExpression<'a>, cx: Cx<'a>) -> Option<(Buffer, f64)> {
    let Expression::Identifier(ident) = new.callee.without_parentheses() else {
      return None;
    };
    let buffer = match ident.name.as_str() {
      "ArrayBuffer" => Buffer::Bytes,
      name => {
        let (_, size, bigint) = TYPED_ARRAYS.iter().find(|(typed, ..)| *typed == name)?;
        Buffer::Typed { size: *size, bigint: *bigint }
      }
    };
    let args = new.arguments.as_slice();
    if !matches!(self.resolve(cx.site.module, ident), Resolved::Global)
      || args.iter().any(|arg| matches!(arg, Argument::SpreadElement(_)))
    {
      return None;
    }
    let length = match buffer {
      // An object in `options` gives `maxByteLength`.
      Buffer::Bytes => {
        if args
          .get(1)
          .is_some_and(|options| !self.value(options.to_expression(), cx.site).is_primitive())
        {
          return None;
        }
        self.index_arg(args.first().map(Argument::to_expression), cx)?
      }
      Buffer::Typed { size, bigint } => self.typed_array_length(args, size, bigint, cx)?,
    };
    (length <= MAX_BUFFER_LENGTH).then_some((buffer, length))
  }

  /// The length of the typed array that `new` with `args` creates. A value that is not an object
  /// is a length, and then the constructor ignores the other arguments. A new typed array gives
  /// its elements, and a new `ArrayBuffer` gives its memory. An array literal gives elements
  /// that convert, and so does an array-like object literal.
  fn typed_array_length(
    &mut self,
    args: &'a [Argument<'a>],
    size: u32,
    bigint: bool,
    cx: Cx<'a>,
  ) -> Option<f64> {
    let Some(first) = args.first().map(Argument::to_expression) else {
      return Some(0.0);
    };
    if let Expression::NewExpression(inner) = first.without_parentheses() {
      return match self.new_buffer(inner, cx)? {
        // A copy between BigInt and number elements throws a `TypeError`.
        (Buffer::Typed { bigint: inner_bigint, .. }, length) => {
          (inner_bigint == bigint).then_some(length)
        }
        (Buffer::Bytes, byte_length) => self.buffer_view_length(args, byte_length, size, cx),
      };
    }
    match self.value(first, cx.site) {
      value @ Value::Lit(_) => {
        let length = integer_arg(&value)?;
        (0.0..=MAX_INDEX).contains(&length).then_some(length)
      }
      Value::Array(arr) if !bigint => {
        let ok = !self.is_array_escaped(&arr)
          && self.each_element(&arr, &mut |_, value| value.is_primitive());
        #[expect(clippy::cast_precision_loss)]
        let length = arr.node.elements.len() as f64;
        ok.then_some(length)
      }
      Value::Object(obj) if !bigint => self.array_like_length(&obj),
      _ => None,
    }
  }

  /// The length of a typed array whose elements have `size` bytes, in the memory of a new
  /// `ArrayBuffer` of `byte_length` bytes: `new TypedArray(buffer, byteOffset, length)`. The
  /// offset must be a multiple of the size, and the view must fit in the memory.
  fn buffer_view_length(
    &mut self,
    args: &'a [Argument<'a>],
    byte_length: f64,
    size: u32,
    cx: Cx<'a>,
  ) -> Option<f64> {
    let size = f64::from(size);
    let offset = self.index_arg(args.get(1).map(Argument::to_expression), cx)?;
    if offset % size != 0.0 {
      return None;
    }
    let length = match args.get(2).map(|arg| self.value(arg.to_expression(), cx.site)) {
      None | Some(Value::Lit(Lit::Undefined)) => None,
      Some(length) => {
        let length = integer_arg(&length)?;
        if !(0.0..=MAX_INDEX).contains(&length) {
          return None;
        }
        Some(length)
      }
    };
    match length {
      None => {
        (byte_length % size == 0.0 && byte_length >= offset).then(|| (byte_length - offset) / size)
      }
      Some(length) => (length.mul_add(size, offset) <= byte_length).then_some(length),
    }
  }

  /// `ToIndex` of an argument. An absent argument is `undefined`, which is 0. `None` when the
  /// conversion can throw or run user code.
  fn index_arg(&mut self, arg: Option<&'a Expression<'a>>, cx: Cx<'a>) -> Option<f64> {
    let Some(arg) = arg else {
      return Some(0.0);
    };
    let index = integer_arg(&self.value(arg, cx.site))?;
    (0.0..=MAX_INDEX).contains(&index).then_some(index)
  }

  /// The length of an array-like object literal that a typed array copies. The literal must not
  /// define `Symbol.iterator`, and like rollup, the analysis assumes that no code adds that key
  /// to `Object.prototype`. Then the copy reads `length` and each index below it, and an index
  /// that the literal does not define reads `undefined`.
  fn array_like_length(&mut self, obj: &ObjValue<'a>) -> Option<f64> {
    if self.is_object_escaped(obj)
      || !matches!(self.proto_of(obj), Proto::Default | Proto::Null)
      || self.has_unknown_keys(obj)
      || self.state.entity(obj.key()).is_some_and(|entity| {
        entity.deopted_keys.iter().any(|key| key == "length" || array_index(key).is_some())
      })
    {
      return None;
    }
    let Slot::Data(length) = self.own_slot(obj, "length") else {
      return None;
    };
    let length = match self.init_value(&length.value, obj.site, obj.holder) {
      Value::Lit(lit) => to_length(&lit),
      _ => return None,
    };
    if length > MAX_BUFFER_LENGTH {
      return None;
    }
    for prop in &obj.node.properties {
      if is_proto_setter(prop) {
        continue;
      }
      let key = self.property_key(prop, obj.site)?;
      #[expect(clippy::cast_precision_loss)]
      let read = key == "length" || array_index(&key).is_some_and(|index| (index as f64) < length);
      if !read {
        continue;
      }
      let ObjectPropertyKind::ObjectProperty(prop) = prop else {
        return None;
      };
      if !self.init_value(&prop.value, obj.site, obj.holder).is_primitive() {
        return None;
      }
    }
    Some(length)
  }

  /// Whether a call of a string method that `STRING_METHODS` does not list cannot throw and runs
  /// no user code.
  fn string_method_ok(
    &mut self,
    call: &'a CallExpression<'a>,
    string: &str,
    method: &str,
    cx: Cx<'a>,
  ) -> bool {
    if call.arguments.iter().any(|arg| matches!(arg, Argument::SpreadElement(_))) {
      return false;
    }
    let mut arg =
      |index: usize| call.arguments.get(index).map(|arg| self.value(arg.to_expression(), cx.site));
    let first = arg(0);
    match method {
      "repeat" => {
        let Some(count) = first.map_or(Some(0.0), |count| integer_arg(&count)) else {
          return false;
        };
        #[expect(clippy::cast_precision_loss)]
        let length = string.encode_utf16().count() as f64;
        count >= 0.0 && count.is_finite() && length * count <= MAX_STRING_LENGTH
      }
      "padStart" | "padEnd" => {
        let Some(max_length) = first.map_or(Some(0.0), |length| integer_arg(&length)) else {
          return false;
        };
        max_length <= MAX_STRING_LENGTH && self.primitive_args_in(call, 1, 2, cx)
      }
      "normalize" => match first {
        None | Some(Value::Lit(Lit::Undefined)) => true,
        Some(Value::Lit(Lit::Str(form))) => {
          matches!(form.as_str(), "NFC" | "NFD" | "NFKC" | "NFKD")
        }
        _ => false,
      },
      // A primitive argument compiles as a pattern. A regular expression runs its builtin
      // methods, and a global or sticky one writes `lastIndex` in `match`.
      "match" | "search" => match first {
        Some(Value::Lit(Lit::Str(pattern))) => is_pattern(&pattern, ""),
        None | Some(Value::Lit(_)) => true,
        Some(Value::RegExp(re)) => {
          !self.is_regexp_escaped(&re)
            && (method != "match" || !re.writes_last_index() || !self.regexp_write_effects(&re))
        }
        _ => false,
      },
      // A regular expression without the `g` flag throws. The method copies the expression, so
      // it does not write `lastIndex`.
      "matchAll" => match first {
        Some(Value::Lit(Lit::Str(pattern))) => is_pattern(&pattern, "g"),
        None | Some(Value::Lit(_)) => true,
        Some(Value::RegExp(re)) => !self.is_regexp_escaped(&re) && re.is_global(),
        _ => false,
      },
      // Locales and options can throw a `RangeError` or a `TypeError`.
      "localeCompare" => {
        let (locales, options) = (arg(1), arg(2));
        first.is_some_and(|that| that.is_primitive())
          && self.locales_ok(locales)
          && self.collator_options_ok(options.as_ref())
      }
      "toLocaleLowerCase" | "toLocaleUpperCase" => self.locales_ok(first),
      _ => false,
    }
  }

  /// Whether `Intl` accepts `locales`: `undefined`, a language tag, or an array literal of
  /// language tags.
  fn locales_ok(&mut self, locales: Option<Value<'a>>) -> bool {
    match locales {
      None | Some(Value::Lit(Lit::Undefined)) => true,
      Some(Value::Lit(Lit::Str(tag))) => is_language_tag(&tag),
      // A hole is skipped, but the analysis treats it like `undefined`, which throws.
      Some(Value::Array(arr)) => self.each_element(
        &arr,
        &mut |_, value| matches!(value, Value::Lit(Lit::Str(tag)) if is_language_tag(&tag)),
      ),
      _ => false,
    }
  }

  /// Whether `Intl.Collator` accepts `options`: `undefined`, or an object literal whose options
  /// have values that the collator accepts. Like rollup, the analysis assumes that no code adds
  /// an option to `Object.prototype`.
  fn collator_options_ok(&mut self, options: Option<&Value<'a>>) -> bool {
    let obj = match options {
      None | Some(Value::Lit(Lit::Undefined)) => return true,
      Some(Value::Object(obj)) => obj,
      _ => return false,
    };
    if self.is_object_escaped(obj) || !matches!(self.proto_of(obj), Proto::Default | Proto::Null) {
      return false;
    }
    COLLATOR_OPTIONS.iter().all(|(name, values)| {
      if self.is_key_deopted(obj, name) {
        return false;
      }
      let value = match self.own_slot(obj, name) {
        Slot::Missing => return true,
        Slot::Data(prop) => self.init_value(&prop.value, obj.site, obj.holder),
        Slot::Method(method) => Value::Function(method_fn(obj, method)),
        Slot::Accessor { .. } | Slot::Unknown => return false,
      };
      let string = match value {
        _ if matches!(values, OptionValues::Bool) => return true,
        Value::Lit(Lit::Undefined) => return true,
        Value::Lit(Lit::Str(string)) => string,
        Value::Lit(Lit::Bool(value)) => (if value { "true" } else { "false" }).into(),
        _ => return false,
      };
      match values {
        OptionValues::Bool => true,
        OptionValues::OneOf(accepted) => accepted.contains(&string.as_str()),
        OptionValues::Type => is_unicode_type(&mut string.split('-').peekable()),
      }
    })
  }

  fn number_method_ok(&mut self, call: &'a CallExpression<'a>, method: &str, cx: Cx<'a>) -> bool {
    // The ranges that do not throw a `RangeError`.
    let (min, max) = match method {
      "valueOf" => return true,
      "toString" => (2.0, 36.0),
      "toFixed" | "toExponential" => (0.0, 100.0),
      "toPrecision" => (1.0, 100.0),
      _ => return false,
    };
    // The methods ignore the other arguments, and `undefined` gives the default.
    match call.arguments.first() {
      None => true,
      Some(arg) => match arg.as_expression().map(|arg| self.value(arg, cx.site)) {
        Some(Value::Lit(Lit::Undefined)) => true,
        Some(value) => integer_arg(&value).is_some_and(|value| (min..=max).contains(&value)),
        None => false,
      },
    }
  }

  /// Whether a change of the regular expression object, such as a write of `lastIndex`, is
  /// visible: included code can read the object.
  pub fn regexp_write_effects(&self, re: &RegExpValue<'a>) -> bool {
    self.is_regexp_escaped(re)
      || match re.holder {
        Some(holder) => self.state.is_included(holder),
        None => self
          .state
          .entity(re.key())
          .is_some_and(|entity| entity.demand.whole || !entity.demand.children.is_empty()),
      }
  }

  /// Whether the arguments at the positions from `start` to `end` (not included) are primitive
  /// values, so their conversion runs no user code. The method ignores or stores the other
  /// arguments. A spread hides the positions.
  fn primitive_args_in(
    &mut self,
    call: &'a CallExpression<'a>,
    start: usize,
    end: usize,
    cx: Cx<'a>,
  ) -> bool {
    call.arguments.iter().enumerate().all(|(index, arg)| match arg {
      Argument::SpreadElement(_) => false,
      _ if index < start || index >= end => true,
      arg => self.value(arg.to_expression(), cx.site).is_primitive(),
    })
  }
}

/// `ToIntegerOrInfinity` of a literal argument. `None` for a value that the analysis does not
/// convert.
fn integer_arg(value: &Value) -> Option<f64> {
  let number = match value {
    Value::Lit(Lit::Str(string)) => string.as_str().string_to_number(),
    Value::Lit(lit) => lit.to_number()?,
    _ => return None,
  };
  Some(if number.is_nan() { 0.0 } else { number.trunc() })
}

/// `ToLength` of a literal.
fn to_length(lit: &Lit) -> f64 {
  let length = integer_arg(&Value::Lit(lit.clone())).unwrap_or_default();
  length.clamp(0.0, MAX_INDEX)
}

/// Whether `new RegExp(pattern, flags)` compiles without a syntax error.
fn is_pattern(pattern: &str, flags: &str) -> bool {
  let allocator = Allocator::default();
  LiteralParser::new(&allocator, pattern, Some(flags), Options::default()).parse().is_ok()
}

fn is_alpha(part: &str) -> bool {
  part.bytes().all(|byte| byte.is_ascii_alphabetic())
}

fn is_alphanumeric(part: &str) -> bool {
  part.bytes().all(|byte| byte.is_ascii_alphanumeric())
}

/// Whether `Intl` accepts a language tag (a `unicode_locale_id` of UTS 35): a language of two or
/// three letters, an optional script, an optional region, variants without a duplicate, then
/// extensions without a duplicate singleton, and an optional private use part. The check
/// rejects a `t` extension, which it does not check.
fn is_language_tag(tag: &str) -> bool {
  let mut parts = tag.split('-').peekable();
  let language = parts.next().unwrap_or_default();
  if !(2..=3).contains(&language.len()) || !is_alpha(language) {
    return false;
  }
  parts.next_if(|script| script.len() == 4 && is_alpha(script));
  parts.next_if(|region| {
    (region.len() == 2 && is_alpha(region))
      || (region.len() == 3 && region.bytes().all(|byte| byte.is_ascii_digit()))
  });
  let mut variants = Vec::new();
  while let Some(variant) = parts.next_if(|variant| {
    is_alphanumeric(variant)
      && ((5..=8).contains(&variant.len())
        || (variant.len() == 4 && variant.as_bytes()[0].is_ascii_digit()))
  }) {
    let variant = variant.to_ascii_lowercase();
    if variants.contains(&variant) {
      return false;
    }
    variants.push(variant);
  }
  let mut singletons = Vec::new();
  while let Some(singleton) = parts.next() {
    if singleton.len() != 1 || !is_alphanumeric(singleton) {
      return false;
    }
    let singleton = singleton.as_bytes()[0].to_ascii_lowercase();
    if singleton == b'x' {
      return parts.peek().is_some()
        && parts.all(|part| (1..=8).contains(&part.len()) && is_alphanumeric(part));
    }
    if singleton == b't' || singletons.contains(&singleton) {
      return false;
    }
    singletons.push(singleton);
    let valid = if singleton == b'u' {
      is_unicode_extension(&mut parts)
    } else {
      let mut any = false;
      while parts.next_if(|part| (2..=8).contains(&part.len()) && is_alphanumeric(part)).is_some() {
        any = true;
      }
      any
    };
    if !valid {
      return false;
    }
  }
  true
}

/// Whether the subtags after a `u` singleton make a `u` extension: attributes, then keywords,
/// each a key with optional types. The check rejects a duplicate attribute or key.
fn is_unicode_extension<'s>(parts: &mut Peekable<impl Iterator<Item = &'s str>>) -> bool {
  let mut seen = Vec::new();
  let mut keyword = false;
  let mut any = false;
  while let Some(part) = parts.peek() {
    let bytes = part.as_bytes();
    if part.len() == 2 && bytes[0].is_ascii_alphanumeric() && bytes[1].is_ascii_alphabetic() {
      keyword = true;
    } else if !((3..=8).contains(&part.len()) && is_alphanumeric(part)) {
      break;
    }
    // A subtag of three or more characters after a key is a type of the key.
    if !keyword || part.len() == 2 {
      let part = part.to_ascii_lowercase();
      if seen.contains(&part) {
        return false;
      }
      seen.push(part);
    }
    parts.next();
    any = true;
  }
  any
}

/// Whether the subtags make a `type` of UTS 35: one or more subtags of three to eight
/// characters.
fn is_unicode_type<'s>(parts: &mut Peekable<impl Iterator<Item = &'s str>>) -> bool {
  parts.peek().is_some() && parts.all(|part| (3..=8).contains(&part.len()) && is_alphanumeric(part))
}
