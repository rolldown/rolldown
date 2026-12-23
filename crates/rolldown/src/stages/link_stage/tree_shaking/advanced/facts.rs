use oxc::{
  ast::ast::{Argument, BindingPattern, Expression},
  semantic::{NodeId, SymbolId},
};
use oxc_str::CompactStr;
use rolldown_common::{ModuleIdx, StmtInfoIdx, SymbolRef};
use rolldown_utils::indexmap::{FxIndexMap, FxIndexSet};
use rustc_hash::{FxHashMap, FxHashSet};

use super::{
  classes::ThisValue,
  collect::{CaughtParams, LocalTdz},
  env::Site,
  value::{ArrValue, ClassValue, FnNode, FnValue, Value},
};

/// A function or an object literal: its module and node id.
pub type NodeKey = (ModuleIdx, NodeId);
/// The key of the effects of a call: the function, and for `new`, the constructor of `this`.
pub type InvokeKey = (NodeKey, Option<NodeKey>);
/// The key of a summary: the function, the constructor of `this`, and the kind.
pub type SummaryKey = (NodeKey, Option<NodeKey>, u8);
/// A binding inside a function: its module and symbol.
pub type LocalKey = (ModuleIdx, SymbolId);

/// Reads that can make a value depend on the set of known calls. Track at most one
/// parameter, so checking whether an argument prefix still applies takes constant space.
#[derive(Clone, Copy, Default)]
pub enum ParamReads {
  #[default]
  None,
  One(LocalKey),
  Untracked,
}

impl ParamReads {
  pub fn merge(&mut self, other: Self) {
    *self = match (*self, other) {
      (Self::None, reads) | (reads, Self::None) => reads,
      (Self::One(a), Self::One(b)) if a == b => Self::One(a),
      _ => Self::Untracked,
    };
  }
}

pub struct ArgJoin<'a> {
  pub len: usize,
  pub value: Value<'a>,
  pub dependency: Option<(LocalKey, Value<'a>)>,
}

/// A list of property keys. `None` is an unknown key.
pub type KeyPath = Vec<Option<CompactStr>>;

/// A place where a write deopt finds the values that the write can change: a binding, the
/// arguments at one parameter position of a function, or the values that a function returns.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum DeoptNode {
  Binding(SymbolRef),
  Args(NodeKey, usize),
  Returns(NodeKey),
}

/// What a write deopt does at the end of its path, apart from the path: a `delete`, a method
/// that only moves elements, and the write (its module and node) whose known values go into
/// elements. A deopt whose path ends with an unknown key makes the objects there escape, so its
/// kind does not matter.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub struct DeoptKind {
  pub deleting: bool,
  pub reordering: bool,
  pub write: Option<(ModuleIdx, NodeId)>,
}

/// A write deopt in progress: the node, the path below it, and the kind.
pub type DeoptFrame = (DeoptNode, KeyPath, DeoptKind);

/// The deepest property path that the analysis keeps apart. A deeper path counts as the whole
/// value below that level.
const MAX_PATH_DEPTH: u32 = 8;

/// The most nodes that one level of a stored path tree keeps below its top level. The keys of a
/// node share the budget of the node, and a key with more keys below it than its share counts as
/// the whole value. Without this limit, a recursive function that passes `k` members of its
/// parameter to itself gives the parameter a tree with `k^8` paths. See
/// internal-docs/advanced-tree-shaking/design.md, principle 9.
const MAX_PATH_WIDTH: usize = 4096;

/// A set of property paths below a binding or a value. `whole` covers every path below the node,
/// which is what an escape means: unknown code can read and write anything below it. An empty
/// tree means that code uses the value itself but reads no property of it.
#[derive(Debug, Default, Clone, PartialEq)]
pub struct PathTree {
  pub whole: bool,
  /// Code reads each own key of the value but uses no value at a key that `children` does not
  /// name. A rest element of an object pattern does this, so a getter at any key runs.
  pub every_key: bool,
  pub children: FxHashMap<CompactStr, PathTree>,
}

impl PathTree {
  pub fn whole() -> Self {
    Self { whole: true, every_key: false, children: FxHashMap::default() }
  }

  /// `sub` below `key`.
  pub fn prefixed(key: &str, sub: PathTree) -> Self {
    let mut children = FxHashMap::default();
    children.insert(CompactStr::new(key), sub);
    Self { whole: false, every_key: false, children }
  }

  /// The demand on the value at `key`, if any.
  pub fn at(&self, key: &str) -> Option<PathTree> {
    if self.whole { Some(Self::whole()) } else { self.children.get(key).cloned() }
  }

  /// Merge `other` into `self`. Returns whether `self` grew.
  pub fn merge(&mut self, other: &PathTree) -> bool {
    if self.whole {
      return false;
    }
    if other.whole {
      self.whole = true;
      self.every_key = false;
      self.children.clear();
      return true;
    }
    let mut changed = other.every_key && !self.every_key;
    self.every_key |= other.every_key;
    for (key, sub) in &other.children {
      match self.children.get_mut(key) {
        Some(existing) => changed |= existing.merge(sub),
        None => {
          self.children.insert(key.clone(), sub.clone());
          changed = true;
        }
      }
    }
    changed
  }

  /// Replace the paths below `depth` levels with `whole`. The keys of the node share `budget`,
  /// and a key with more keys below it than its share becomes `whole`. So each level below the
  /// keys of the node has at most `budget` nodes.
  fn cap(&mut self, depth: u32, budget: usize) {
    if self.whole || self.children.is_empty() {
      return;
    }
    if depth == 0 {
      self.whole = true;
      self.children.clear();
      return;
    }
    let share = budget / self.children.len();
    for sub in self.children.values_mut() {
      if sub.children.len() > share {
        sub.whole = true;
        sub.children.clear();
      } else {
        sub.cap(depth - 1, share);
      }
    }
  }

  /// Whether the tree has at most one key on each level.
  fn is_single_path(&self) -> bool {
    self.children.len() <= 1 && self.children.values().all(PathTree::is_single_path)
  }

  /// Merge `demand` into a stored tree, and keep the tree inside the limits. Returns whether
  /// the tree grew. A single path, such as the demand of a member read, adds at most one key
  /// on each level, so only its depth needs the cap. A wider demand, such as the demand of a
  /// parameter that goes to an argument, can multiply the paths, so the whole tree gets the cap.
  fn merge_capped(&mut self, demand: &PathTree) -> bool {
    if self.whole {
      return false;
    }
    if demand.is_single_path() {
      let mut demand = demand.clone();
      demand.cap(MAX_PATH_DEPTH, usize::MAX);
      return self.merge(&demand);
    }
    if !self.merge(demand) {
      return false;
    }
    self.cap(MAX_PATH_DEPTH, MAX_PATH_WIDTH);
    true
  }
}

/// Facts about a top-level binding of an analyzed module. Keyed by its canonical ref.
#[derive(Debug, Default)]
pub struct BindingFacts {
  /// The paths that included code reads. `whole` means the binding escaped.
  pub demand: PathTree,
  /// A write to the binding exists in code that the analysis visited, so its value is unknown.
  pub reassigned: bool,
  /// A cached run of literal arguments can depend on this binding's initializer.
  pub used_in_literal_run: bool,
  /// The inclusion engine included the binding.
  pub included: bool,
}

/// Facts about an object literal, an array literal, a function, or a class, keyed by its module
/// and node id.
#[derive(Debug, Default)]
#[expect(clippy::struct_excessive_bools)]
pub struct EntityFacts {
  /// Unknown code can read and write the object, so every property is unknown. For a function,
  /// unknown code can also call it, so its parameters are unknown and its return values escape.
  pub escaped: bool,
  /// The paths that included code can read from the objects that the literal creates. It is the
  /// union of the demands of the walks of the literal.
  pub demand: PathTree,
  /// Properties that a visited write or `delete` changed.
  pub deopted_keys: FxHashSet<CompactStr>,
  /// Properties that a visited `delete` can remove. Then a read or a write can reach the
  /// prototype.
  pub deleted_keys: FxHashSet<CompactStr>,
  /// A visited write with an unknown key exists.
  pub all_keys_deopted: bool,
  /// `Object.freeze` can freeze the objects, so a write or a `delete` can throw.
  pub frozen: bool,
  /// For an array literal: a visited write can have put a value that the analysis does not
  /// know, or a hole, in an element. A change that only moves elements, such as `sort`, does not
  /// set it. A write whose values the analysis knows goes to `State::element_writes` instead.
  pub new_elements: bool,
}

/// The values that a write puts in the elements of an array literal.
#[derive(Debug, Clone, Copy)]
pub enum ElementValues<'a> {
  /// The value of an assignment to an element.
  Expr(&'a Expression<'a>),
  /// The arguments that a method, such as `push`, stores.
  Args(&'a [Argument<'a>]),
  /// A hole, which a read sees as `undefined`.
  Hole,
}

/// A visited write (the node `node`) that puts known values in the elements of an array literal.
#[derive(Debug, Clone, Copy)]
pub struct ElementWrite<'a> {
  pub site: Site,
  pub node: NodeId,
  pub values: ElementValues<'a>,
}

/// Syntactic facts about functions and object literals. They never change, so they stay valid
/// for the whole build.
#[derive(Default)]
pub struct SyntaxCache {
  /// Whether a function (or the methods of an object literal) reads `this` or `super`.
  pub uses_this: FxHashMap<(ModuleIdx, NodeId), bool>,
  /// Whether a function reads its own `arguments` object.
  pub uses_arguments: FxHashMap<(ModuleIdx, NodeId), bool>,
  /// Whether code of a class can reach the class object in a way that the analysis does not
  /// track.
  pub class_opaque: FxHashMap<(ModuleIdx, NodeId), bool>,
  /// The temporal dead zone facts of the local bindings of each top-level statement.
  pub local_tdz: FxHashMap<(ModuleIdx, StmtInfoIdx), LocalTdz>,
  /// The functions of each module that are methods, getters, setters, or constructors.
  pub methods: FxHashMap<ModuleIdx, FxHashSet<NodeId>>,
  /// The definition calls of each module on a held object literal that no other code can see.
  /// See `collect::held_definitions`.
  pub held_definitions: FxHashMap<ModuleIdx, FxHashSet<NodeId>>,
  /// The parameters of each function whose arguments a catching `try` block in the function can
  /// call.
  pub caught_params: FxHashMap<(ModuleIdx, NodeId), CaughtParams>,
}

/// A call of a known function that can run.
#[derive(Debug, Clone, Copy)]
pub struct CallRecord<'a> {
  pub site: Site,
  pub args: CallArgs<'a>,
}

/// The arguments of a call of a known function.
#[derive(Debug, Clone, Copy)]
pub enum CallArgs<'a> {
  /// The arguments of a call or a `new` in the code.
  Ast(&'a [Argument<'a>]),
  /// A builtin array method calls the callback with an element, its index, and the array.
  Each { arr: ArrValue<'a> },
  /// `reduce` and `reduceRight` call the callback with the accumulator, an element, its index,
  /// and the array. The accumulator starts as `initial`, or as an element when `initial` is
  /// `None`, and then it is the value that the last call returned.
  Reduce { arr: ArrValue<'a>, initial: Option<&'a Expression<'a>>, callback: FnValue<'a> },
  /// `sort` calls the comparator with two elements.
  Compare { arr: ArrValue<'a> },
}

/// A parameter of a function.
#[derive(Debug, Clone, Copy)]
pub struct ParamInfo<'a> {
  pub module: ModuleIdx,
  pub func: FnNode<'a>,
  /// The position of the parameter. For the rest parameter, the number of other parameters.
  pub index: usize,
  /// The pattern of the parameter, when the binding is inside a destructuring pattern.
  pub pattern: Option<&'a BindingPattern<'a>>,
  pub rest: bool,
  /// The parameter has a default value.
  pub has_default: bool,
}

/// A result about a function that a cache keeps for the pass.
#[derive(Debug, Clone, Copy)]
pub enum Summary<'a> {
  /// The value that the calls return.
  Return(FnValue<'a>),
  /// The effects of a call, or of `new` (`true`) with the value of `this`.
  Invoke(FnValue<'a>, ThisValue<'a>, bool),
}

impl Summary<'_> {
  pub fn key(&self) -> SummaryKey {
    match self {
      Summary::Return(func) => (func.key(), None, 0),
      Summary::Invoke(func, _, false) => (func.key(), None, 1),
      Summary::Invoke(func, this, true) => (func.key(), this.ctor_key(), 2),
    }
  }
}

/// The initializer of a binding inside a function.
#[derive(Debug, Clone, Copy)]
pub struct LocalInit<'a> {
  pub init: &'a Expression<'a>,
  /// The pattern of the declaration, when the binding is inside a destructuring pattern.
  pub pattern: Option<&'a BindingPattern<'a>>,
  pub site: Site,
}

/// The value that a `for...of` loop variable inside a function iterates. The variable takes each
/// element.
#[derive(Debug, Clone, Copy)]
pub struct LoopVar<'a> {
  pub right: &'a Expression<'a>,
  pub site: Site,
}

/// The mutable state of the analysis. Every fact only grows, which makes the fixpoint
/// terminate.
#[derive(Default)]
#[expect(clippy::struct_excessive_bools)]
pub struct State<'a> {
  /// Facts about top-level bindings (keyed by the canonical ref) and about bindings inside
  /// functions (keyed by their own ref).
  pub bindings: FxHashMap<SymbolRef, BindingFacts>,
  pub entities: FxHashMap<NodeKey, EntityFacts>,
  /// Locals (parameters included) that included code reads.
  pub used_locals: FxHashSet<LocalKey>,
  /// For each known function, the calls of it that can run: calls in included code, and calls
  /// that an effect check or a value evaluation saw. Keyed by the call.
  pub calls: FxHashMap<NodeKey, FxIndexMap<NodeKey, CallRecord<'a>>>,
  /// Runs of literal arguments, keyed by function, parameter index and first call.
  /// Each entry holds the exclusive end and the join of just that run.
  pub literal_arg_runs: FxHashMap<(NodeKey, usize, usize), (usize, Value<'a>)>,
  /// For each function, the demand on the values that its calls return.
  pub return_demands: FxHashMap<NodeKey, PathTree>,
  /// For each function, the write deopts of its parameters: an argument position, the path
  /// below the argument, and the kind. They apply to the argument of each call.
  pub arg_deopts: FxHashMap<NodeKey, FxIndexSet<(usize, KeyPath, DeoptKind)>>,
  pub params: FxHashMap<LocalKey, ParamInfo<'a>>,
  pub local_inits: FxHashMap<LocalKey, LocalInit<'a>>,
  pub loop_vars: FxHashMap<LocalKey, LoopVar<'a>>,
  /// Function declarations inside functions and blocks.
  pub local_fns: FxHashMap<LocalKey, FnValue<'a>>,
  /// Class declarations inside functions and blocks. A class declaration can run more than one
  /// time, so its value has no holder.
  pub local_classes: FxHashMap<LocalKey, ClassValue<'a>>,
  /// Functions whose parameters are in `params`.
  pub registered_fns: FxHashSet<NodeKey>,
  /// Modules with a direct `eval` in included code.
  pub live_evals: FxHashSet<ModuleIdx>,
  /// Functions that a catching `try` block can call through a parameter. The walk keeps the code
  /// of their bodies that runs. See internal-docs/advanced-tree-shaking/design.md.
  pub caught_fns: FxHashSet<NodeKey>,
  /// For each array literal, the visited writes that put known values in its elements.
  pub element_writes: FxHashMap<NodeKey, Vec<ElementWrite<'a>>>,
  /// Owners of facts changed since the last pass. Used only to prioritize work.
  changed_modules: FxHashSet<ModuleIdx>,
  /// Counts every fact change, so a caller can see whether an action changed a fact.
  pub generation: u64,
  /// Per-pass caches. Facts can change during a pass, so a cached result can be too
  /// optimistic. A pass that changes a fact always causes one more pass, and that pass starts
  /// with empty caches.
  pub call_effects: FxHashMap<InvokeKey, bool>,
  /// The effects of `new`, keyed by the function that runs and the constructor of `this`. A
  /// parent constructor runs with the object of a derived class.
  pub construct_effects: FxHashMap<InvokeKey, bool>,
  pub return_values: FxHashMap<NodeKey, (Value<'a>, ParamReads)>,
  pub param_values: FxHashMap<LocalKey, Value<'a>>,
  /// A prefix can survive a new call if its parameter dependency still has the same value.
  /// See internal-docs/advanced-tree-shaking/implementation.md.
  pub arg_joins: FxHashMap<(NodeKey, usize), ArgJoin<'a>>,
  pub param_reads: ParamReads,
  /// Only extend a prefix from summaries computed since the last non-call fact change.
  pub fresh_summaries: bool,
  /// Functions and bindings whose analysis is in progress, to stop recursion.
  pub active_calls: FxHashSet<InvokeKey>,
  pub active_constructs: FxHashSet<InvokeKey>,
  pub active_returns: FxHashSet<NodeKey>,
  pub active_bindings: FxHashSet<SymbolRef>,
  /// The write deopts in progress. See `Analyzer::widen_deopt`.
  pub active_deopts: Vec<DeoptFrame>,
  pub active_params: FxHashSet<LocalKey>,
  /// A write deopt went too deep to follow, so no object literal has a known property.
  pub all_objects_deopted: bool,
  /// The deopt in progress is the one of a `delete`.
  pub deleting: bool,
  /// The deopt in progress is the one of a method that only moves or removes elements.
  pub reordering: bool,
  /// The values that the write of the deopt in progress puts in elements, when the analysis
  /// knows them.
  pub element_values: Option<ElementWrite<'a>>,
  /// An effect check assumed that a function in progress has no effects. A result that
  /// depends on that assumption must not go into the cache.
  pub used_assumption: bool,
  pub depth: u32,
  /// An outermost evaluation runs with retries, so a summary that it reaches too deep can wait.
  /// See `Analyzer::with_retry`.
  pub retrying: bool,
  /// The result in progress depends on a deferred summary, so no cache keeps it.
  pub cut: bool,
  /// The summaries that the evaluation deferred.
  pub deferred: Vec<Summary<'a>>,
  /// The summaries whose computation from depth 0 is in progress.
  pub warming: FxHashSet<SummaryKey>,
  pub syntax: SyntaxCache,
}

impl<'a> State<'a> {
  pub fn begin_pass(&mut self) -> FxHashSet<ModuleIdx> {
    self.clear_caches();
    self.arg_joins.clear();
    std::mem::take(&mut self.changed_modules)
  }

  pub fn clear_caches(&mut self) {
    self.call_effects.clear();
    self.construct_effects.clear();
    self.return_values.clear();
    self.param_values.clear();
    self.fresh_summaries = true;
    // An evaluation already in progress can have read an old parameter value.
    self.param_reads = ParamReads::Untracked;
  }

  fn changed(&mut self, module: ModuleIdx) {
    self.invalidate_arg_joins();
    self.mark_changed(module);
  }

  fn mark_changed(&mut self, module: ModuleIdx) {
    self.changed_modules.insert(module);
    self.generation += 1;
  }

  fn invalidate_arg_joins(&mut self) {
    self.arg_joins.clear();
    self.fresh_summaries = false;
    self.param_reads = ParamReads::Untracked;
  }

  pub fn finish_param_reads(&mut self, outer: ParamReads) -> ParamReads {
    let reads = std::mem::replace(&mut self.param_reads, outer);
    self.param_reads.merge(reads);
    reads
  }

  pub fn binding_mut(&mut self, symbol_ref: SymbolRef) -> &mut BindingFacts {
    self.bindings.entry(symbol_ref).or_default()
  }

  pub fn mark_included(&mut self, symbol_ref: SymbolRef) {
    let facts = self.binding_mut(symbol_ref);
    if !facts.included {
      facts.included = true;
      self.changed(symbol_ref.owner);
    }
  }

  pub fn mark_reassigned(&mut self, symbol_ref: SymbolRef) {
    let facts = self.binding_mut(symbol_ref);
    if !facts.reassigned {
      facts.reassigned = true;
      if facts.used_in_literal_run {
        self.literal_arg_runs.clear();
      }
      self.changed(symbol_ref.owner);
    }
  }

  pub fn add_demand(&mut self, symbol_ref: SymbolRef, demand: &PathTree) {
    if self.binding_mut(symbol_ref).demand.merge_capped(demand) {
      self.changed(symbol_ref.owner);
    }
  }

  pub fn add_caught_fn(&mut self, key: NodeKey) {
    if self.caught_fns.insert(key) {
      self.changed(key.0);
    }
  }

  pub fn escape_entity(&mut self, key: NodeKey) {
    let facts = self.entities.entry(key).or_default();
    if !facts.escaped {
      facts.escaped = true;
      self.changed(key.0);
    }
  }

  pub fn add_entity_demand(&mut self, key: NodeKey, demand: &PathTree) {
    if self.entities.entry(key).or_default().demand.merge_capped(demand) {
      self.changed(key.0);
    }
  }

  pub fn deopt_entity_key(&mut self, key: NodeKey, prop: Option<&str>) {
    let deleting = self.deleting;
    let facts = self.entities.entry(key).or_default();
    let mut changed = match prop {
      Some(prop) => !facts.all_keys_deopted && facts.deopted_keys.insert(CompactStr::new(prop)),
      None => !std::mem::replace(&mut facts.all_keys_deopted, true),
    };
    if deleting && let Some(prop) = prop {
      changed |= facts.deleted_keys.insert(CompactStr::new(prop));
    }
    if changed {
      self.changed(key.0);
    }
  }

  pub fn mark_new_elements(&mut self, key: NodeKey) {
    let facts = self.entities.entry(key).or_default();
    if !facts.new_elements {
      facts.new_elements = true;
      self.changed(key.0);
    }
  }

  /// A write puts values in elements of the arrays of the literal `key`. `hole` adds a hole,
  /// for a write past the end. Without known values, the elements become unknown.
  pub fn add_element_write(&mut self, key: NodeKey, hole: bool) {
    let Some(write) = self.element_values else {
      self.mark_new_elements(key);
      return;
    };
    let writes = self.element_writes.entry(key).or_default();
    let mut changed = false;
    if !writes
      .iter()
      .any(|known| known.node == write.node && known.site.module == write.site.module)
    {
      writes.push(write);
      changed = true;
    }
    if hole && !writes.iter().any(|known| matches!(known.values, ElementValues::Hole)) {
      writes.push(ElementWrite { values: ElementValues::Hole, ..write });
      changed = true;
    }
    if changed {
      self.changed(key.0);
    }
  }

  pub fn freeze_entity(&mut self, key: NodeKey) {
    let facts = self.entities.entry(key).or_default();
    if !facts.frozen {
      facts.frozen = true;
      self.changed(key.0);
    }
  }

  pub fn deopt_all_objects(&mut self) {
    if !self.all_objects_deopted {
      self.all_objects_deopted = true;
      self.invalidate_arg_joins();
      // No single owner. The final full pass must see this change.
      self.generation += 1;
    }
  }

  /// Returns whether the module is new.
  pub fn mark_live_eval(&mut self, module: ModuleIdx) -> bool {
    if self.live_evals.insert(module) {
      self.changed(module);
      return true;
    }
    false
  }

  pub fn mark_local_used(&mut self, key: LocalKey) {
    if self.used_locals.insert(key) {
      self.changed(key.0);
    }
  }

  /// Invalidate summaries immediately. A write through the next argument can use a cached
  /// return value to select its target, and we only apply each argument deopt once.
  pub fn record_call(&mut self, func: NodeKey, call: NodeKey, record: CallRecord<'a>) -> bool {
    let calls = self.calls.entry(func).or_default();
    if calls.contains_key(&call) {
      return false;
    }
    calls.insert(call, record);
    self.clear_caches();
    self.mark_changed(func.0);
    true
  }

  pub fn add_return_demand(&mut self, func: NodeKey, demand: &PathTree) {
    if self.return_demands.entry(func).or_default().merge_capped(demand) {
      self.changed(func.0);
    }
  }

  /// The kind of the write deopt in progress.
  pub fn deopt_kind(&self) -> DeoptKind {
    DeoptKind {
      deleting: self.deleting,
      reordering: self.reordering,
      write: self.element_values.map(|write| (write.site.module, write.node)),
    }
  }

  /// Returns whether the deopt is new. A known deopt `E + [None]` makes the objects below `E`
  /// escape, so it covers each path below `E`.
  pub fn add_arg_deopt(
    &mut self,
    func: NodeKey,
    index: usize,
    path: &[Option<CompactStr>],
    kind: DeoptKind,
  ) -> bool {
    let deopts = self.arg_deopts.entry(func).or_default();
    let mut probe = (index, Vec::with_capacity(path.len() + 1), DeoptKind::default());
    for key in path {
      probe.1.push(None);
      if deopts.contains(&probe) {
        return false;
      }
      probe.1.pop();
      probe.1.push(key.clone());
    }
    if !path.last().is_some_and(Option::is_none) {
      probe.2 = kind;
    }
    if !deopts.insert(probe) {
      return false;
    }
    self.changed(func.0);
    true
  }

  /// A write deopt follows the initializer of a local, so a new initializer is a new fact.
  pub fn register_local_init(&mut self, key: LocalKey, init: LocalInit<'a>) {
    if let std::collections::hash_map::Entry::Vacant(entry) = self.local_inits.entry(key) {
      entry.insert(init);
      self.changed(key.0);
    }
  }

  /// A write with a loop variable as key names an element, so a new loop is a new fact.
  pub fn register_loop_var(&mut self, key: LocalKey, var: LoopVar<'a>) {
    if let std::collections::hash_map::Entry::Vacant(entry) = self.loop_vars.entry(key) {
      entry.insert(var);
      self.changed(key.0);
    }
  }

  pub fn is_included(&self, symbol_ref: SymbolRef) -> bool {
    self.bindings.get(&symbol_ref).is_some_and(|facts| facts.included)
  }

  pub fn is_reassigned(&self, symbol_ref: SymbolRef) -> bool {
    self.bindings.get(&symbol_ref).is_some_and(|facts| facts.reassigned)
  }

  pub fn is_escaped(&self, symbol_ref: SymbolRef) -> bool {
    self.bindings.get(&symbol_ref).is_some_and(|facts| facts.demand.whole)
  }

  pub fn demand(&self, symbol_ref: SymbolRef) -> PathTree {
    self.bindings.get(&symbol_ref).map(|facts| facts.demand.clone()).unwrap_or_default()
  }

  pub fn entity(&self, key: NodeKey) -> Option<&EntityFacts> {
    self.entities.get(&key)
  }

  pub fn return_demand(&self, func: NodeKey) -> PathTree {
    self.return_demands.get(&func).cloned().unwrap_or_default()
  }
}
