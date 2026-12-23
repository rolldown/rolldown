use std::cell::OnceCell;
use std::collections::hash_map::Entry;

use rustc_hash::FxHashMap;

use oxc::semantic::{ScopeId, Scoping, SymbolId};
use oxc::syntax::keyword::{GLOBAL_OBJECTS, RESERVED_KEYWORDS};
use oxc_str::{CompactStr, Ident, IdentHashSet};

use rolldown_common::{
  EcmaModuleAstUsage, ModuleIdx, NormalModule, OutputFormat, StmtInfoMeta, SymbolRef, SymbolRefDb,
  SymbolRefDbForModule, WrapKind,
};
use rolldown_utils::concat_string;
#[cfg(not(target_family = "wasm"))]
use rolldown_utils::rayon::{ParallelIterator, ParallelSlice};

use crate::stages::link_stage::LinkStageOutput;
use crate::utils::chunk::conflict_resolver::ConflictResolver;

/// The kind of a top-level binding. The kind decides how the renamer gives the binding a name.
/// See internal-docs/renaming/design.md.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RootBindingKind {
  /// Source code declares the binding, or the binding gets its name from the source (an external
  /// import binding). The binding keeps its original name when that name is free at the top level.
  Authored,
  /// Rolldown makes the binding: for example a wrapper binding, a namespace object, an interop
  /// binding or a runtime helper. The finalizer prints references to it at any depth. Thus it
  /// never takes a name that an inner binding uses ([`InnerBindingNames`]), and no source binding
  /// can capture these references.
  Synthesized,
}

/// The names that the *inner* scopes of the chunk bind. Inner scopes are the scopes below the top
/// level of the chunk in the output: the nested scopes of each module, and the root scope of each
/// CJS-wrapped module. The finalizer prints that root scope as the body of the
/// `__commonJS((exports, module) => { ... })` closure.
///
/// The renamer builds this set on first use. Thus a chunk with no synthesized binding does not pay
/// for it.
pub struct InnerBindingNames<'a> {
  /// Each module's scoping, and whether its root scope is an inner scope.
  scopings: Vec<(&'a Scoping, bool)>,
  names: OnceCell<IdentHashSet<'a>>,
}

impl<'a> InnerBindingNames<'a> {
  pub fn new(scopings: Vec<(&'a Scoping, bool)>) -> Self {
    Self { scopings, names: OnceCell::new() }
  }

  fn contains(&self, name: &str) -> bool {
    self
      .names
      .get_or_init(|| {
        let collect_slice = |slice: &[(&'a Scoping, bool)]| {
          let mut names = IdentHashSet::default();
          for (scoping, root_is_inner) in slice {
            // Walk the symbol table rather than each scope's bindings map: it is one contiguous
            // array, and nearly every symbol is a binding of some scope.
            let root_scope_id = scoping.root_scope_id();
            for symbol_id in scoping.symbol_ids() {
              let name = scoping.symbol_ident(symbol_id);
              if scoping.symbol_scope_id(symbol_id) == root_scope_id
                // Facades are created in the root scope but never bound there.
                && (!root_is_inner || scoping.get_binding(root_scope_id, name) != Some(symbol_id))
              {
                continue;
              }
              names.insert(name);
            }
          }
          names
        };
        #[cfg(not(target_family = "wasm"))]
        if self.scopings.len() >= 256 {
          return self.scopings.par_chunks(256).map(collect_slice).reduce(
            IdentHashSet::default,
            |mut acc, mut set| {
              if acc.len() < set.len() {
                std::mem::swap(&mut acc, &mut set);
              }
              acc.extend(set);
              acc
            },
          );
        }
        collect_slice(&self.scopings)
      })
      .contains(&Ident::from(name))
  }
}

impl std::fmt::Debug for InnerBindingNames<'_> {
  fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
    f.debug_struct("InnerBindingNames").finish_non_exhaustive()
  }
}

#[derive(Debug)]
pub struct Renamer<'name> {
  /// Shared conflict-suffix engine; owns the set of taken top-level names.
  resolver: ConflictResolver,
  /// Final symbol → name mappings.
  canonical_names: FxHashMap<SymbolRef, CompactStr>,
  symbol_db: &'name SymbolRefDb,
  inner_binding_names: InnerBindingNames<'name>,
  catch_var_name_groups: FxHashMap<SymbolRef, SymbolRef>,
}

impl<'name> Renamer<'name> {
  pub fn with_capacity(
    symbol_db: &'name SymbolRefDb,
    format: OutputFormat,
    inner_binding_names: InnerBindingNames<'name>,
    estimated_symbols: usize,
  ) -> Self {
    // The fixed names the format prints: names rolldown prints without choosing them, which must
    // resolve to the host's or the language's binding. See internal-docs/renaming/design.md.
    // The format's own bindings are ported from
    // https://github.com/rollup/rollup/blob/master/src/Chunk.ts#L1377-L1394, plus `Symbol` for the
    // export code's `Object.defineProperty(exports, Symbol.toStringTag, ...)`.
    let format_reserved: &[&str] = match format {
      OutputFormat::Esm => &[],
      OutputFormat::Cjs => &["module", "require", "__filename", "__dirname", "exports", "Symbol"],
      OutputFormat::Iife | OutputFormat::Umd => &["exports", "Symbol"], // Also for AMD, but we don't support it yet.
    };
    // Reserved in every chunk, as Rollup does
    // (https://github.com/rollup/rollup/blob/bfbea66569491f5466fbba99de2ba6a0225f851b/src/Chunk.ts#L1359).
    // The fixed names a module body prints are reserved per chunk (`fixed_names_in_module_body`).
    let chunk_globals = ["Object", "Promise"];

    let reserved_count =
      format_reserved.len() + chunk_globals.len() + RESERVED_KEYWORDS.len() + GLOBAL_OBJECTS.len();
    Self {
      canonical_names: FxHashMap::with_capacity_and_hasher(
        estimated_symbols,
        rustc_hash::FxBuildHasher,
      ),
      symbol_db,
      resolver: ConflictResolver::new_with_reserved_and_capacity(
        format_reserved
          .iter()
          .chain(&chunk_globals)
          .chain(RESERVED_KEYWORDS)
          .chain(GLOBAL_OBJECTS)
          .map(|s| CompactStr::new(s)),
        reserved_count + estimated_symbols,
      ),
      inner_binding_names,
      catch_var_name_groups: FxHashMap::default(),
    }
  }

  /// Coordinate catch/var names without linking their values. Same-named Annex B block
  /// functions must follow too. See internal-docs/renaming/implementation.md.
  pub fn add_catch_var_name_groups(&mut self, module_idx: ModuleIdx, scoping: &Scoping) {
    if scoping.catch_var_bindings().next().is_none() {
      return;
    }
    let groups = scoping
      .catch_var_bindings()
      .map(|(_, var)| ((scoping.symbol_scope_id(var), scoping.symbol_ident(var)), var))
      .collect::<FxHashMap<_, _>>();
    if groups.is_empty() {
      return;
    }
    for (scope_id, bindings) in scoping.iter_bindings() {
      let var_scope = scoping
        .scope_ancestors(scope_id)
        .find(|&scope| scoping.scope_flags(scope).is_var())
        .expect("every binding has an enclosing var scope");
      for (&name, &symbol) in bindings {
        if scoping.scope_flags(var_scope).is_strict_mode()
          && !scoping.symbol_flags(symbol).is_function_scoped_declaration()
        {
          continue;
        }
        if let Some(&var) = groups.get(&(var_scope, name)) {
          self.catch_var_name_groups.insert((module_idx, symbol).into(), (module_idx, var).into());
        }
      }
    }
  }

  /// Returns the canonical name for a symbol if it has an explicit entry in this renamer.
  ///
  /// Returns `None` when no explicit canonical name has been recorded for the symbol in
  /// this renamer, i.e. the symbol has not yet been processed by the renaming pass.
  /// Once a symbol is processed, it always has an explicit entry here, even if its
  /// canonical name is identical to its original name. Callers must treat all `None`
  /// cases identically and fall back to `symbol_db` to determine the effective name
  /// during code generation.
  pub fn get_canonical_name(&self, symbol_ref: SymbolRef) -> Option<&CompactStr> {
    let symbol_ref = self.catch_var_name_groups.get(&symbol_ref).copied().unwrap_or(symbol_ref);
    let canonical_ref = self.symbol_db.canonical_ref_for(symbol_ref);
    self.canonical_names.get(&canonical_ref)
  }

  /// Returns the symbol and top-level name that the finalizer prints for `symbol_ref`. The
  /// finalizer prints a namespace alias through its namespace binding (`import_foo.default`,
  /// `node_path.join`). Thus a local with the name of that binding can capture the reference.
  /// This function does the same as `finalized_expr_for_symbol_ref`.
  pub fn printed_binding(&self, symbol_ref: SymbolRef) -> Option<(SymbolRef, CompactStr)> {
    let symbol_ref = self.symbol_db.canonical_ref_resolving_namespace(symbol_ref);
    self.get_canonical_name(symbol_ref).map(|name| (symbol_ref, name.clone()))
  }

  #[inline]
  pub fn reserve_str(&mut self, name: &str) {
    self.resolver.reserve_str(name);
  }

  /// Check if a candidate name is available for a top-level symbol, so that no binding of its
  /// module captures a reference to the symbol or collides with it.
  ///
  /// This function stops the renamer from giving a top-level symbol a name that a scope of its
  /// module already binds. A nested binding with that name would capture the references to the
  /// top-level symbol.
  ///
  /// A renamed candidate must not be equal to any binding of the module that owns the symbol, in
  /// any scope. This is also true for the entry module, because no later pass renames a nested
  /// binding that captures the references of a module to its own renamed top-level symbol. The root
  /// bindings count too: the finalizer prints the root bindings of a CJS-wrapped module inside its
  /// CJS closure, so the conflict resolver does not see them, and a duplicate declaration would
  /// result. The original name can be shadowed, because the author wrote that shadowing
  /// intentionally.
  ///
  /// # Example: why a renamed candidate must avoid nested bindings
  ///
  /// ```js
  /// // entry.js
  /// import { foo } from './dep.js';  // `foo` has a conflict, so the renamer tries `foo$1`.
  /// function bar(foo$1) {            // A nested binding `foo$1` exists.
  ///   console.log(foo$1);            // This reference would read the wrong value.
  /// }
  /// console.log(foo);                // This reference must read the import.
  /// ```
  ///
  /// If the renamer gave the import the name `foo$1`, the nested parameter would capture it. Thus
  /// `is_name_available("foo$1", ...)` returns `false`, and the renamer tries `foo$2`.
  ///
  /// # Example: why the original name can be shadowed
  ///
  /// ```js
  /// // entry.js
  /// import { value } from './dep.js';  // The original name is `value`.
  /// function helper(value) {           // The nested `value` shadows the import intentionally.
  ///   return value * 2;                // The author wants the parameter here.
  /// }
  /// console.log(value);                // This reference reads the import.
  /// ```
  ///
  /// Here the author wrote a parameter `value` that shadows the import intentionally. This
  /// function allows it (`is_original_name = true`), so the import keeps its name `value`.
  #[inline]
  fn is_name_available_with(
    symbol_db: &SymbolRefDb,
    candidate_name: &str,
    symbol_ref: SymbolRef,
    is_original_name: bool,
  ) -> bool {
    // Renamed candidates must not conflict with any binding of the own module
    // (original names are allowed to shadow - that's intentional)
    is_original_name || !has_binding(symbol_db, symbol_ref.owner, candidate_name)
  }

  /// Assign a canonical name to a symbol that the finalizer prints at the top level of the chunk.
  /// The name is different from all other top-level names. `kind` decides which inner names the
  /// name must also avoid (see [`RootBindingKind`]).
  pub fn add_symbol_in_root_scope(&mut self, symbol_ref: SymbolRef, kind: RootBindingKind) {
    let canonical_ref = symbol_ref.canonical_ref(self.symbol_db);

    // Fuse the dedup check and the final insert into a single `canonical_names` probe via the
    // entry API. An Occupied slot means this canonical_ref was already assigned, so re-adding is
    // a no-op — and we still skip building the owned name on that path (dedup-before-alloc).
    let Entry::Vacant(slot) = self.canonical_names.entry(canonical_ref) else {
      return;
    };

    let original_name = self.symbol_db.original_name(canonical_ref);

    // Bind the fields the `accept` closure reads as locals so the borrow of
    // `self.resolver` (mutable, in `resolve`) does not overlap a borrow of `self`.
    let symbol_db = self.symbol_db;
    let inner_binding_names = &self.inner_binding_names;
    let resolved = self.resolver.resolve(original_name, |candidate, is_original| match kind {
      RootBindingKind::Authored => {
        Self::is_name_available_with(symbol_db, candidate, canonical_ref, is_original)
      }
      RootBindingKind::Synthesized => !inner_binding_names.contains(candidate),
    });
    slot.insert(resolved);
  }

  /// Returns a name for a synthesized top-level binding that has no symbol, for example a
  /// cross-chunk `require_*` binding or a bridge. Like each synthesized binding, the name avoids
  /// the inner names of the chunk.
  pub fn create_conflictless_name(&mut self, hint: &str) -> CompactStr {
    let inner_binding_names = &self.inner_binding_names;
    self
      .resolver
      .resolve(CompactStr::new(hint), |candidate, _| !inner_binding_names.contains(candidate))
  }

  /// Rename an inner binding: a nested-scope binding, or a root-scope binding of a CJS-wrapped
  /// module. After the rename, the binding no longer captures a reference in its scope that must
  /// resolve to an outer binding.
  ///
  /// No top-level binding uses the new name, and no binding of the same module uses it, in any
  /// scope. Thus the new name cannot capture a reference. It also cannot collide with a sibling
  /// binding, for example a `child$1` from the Gleam convention for variable shadowing, or a root
  /// local of a CJS-wrapped module that kept its original name. Thus this function needs no more
  /// checks, and the rename never causes a second rename.
  pub fn rename_inner_binding(
    &mut self,
    mut symbol_ref: SymbolRef,
    original_name: &str,
    root_scope_is_inner: bool,
  ) {
    if let Some(&var_ref) = self.catch_var_name_groups.get(&symbol_ref) {
      let scoping = self.symbol_db[var_ref.owner].as_ref().unwrap().ast_scopes.scoping();
      if symbol_ref != var_ref
        && !root_scope_is_inner
        && scoping.symbol_scope_id(var_ref.symbol) == scoping.root_scope_id()
        && self.canonical_names.contains_key(&var_ref)
      {
        for (&member, group) in &mut self.catch_var_name_groups {
          if *group == var_ref && member != var_ref {
            *group = symbol_ref;
          }
        }
      } else {
        symbol_ref = var_ref;
      }
    }
    let canonical_ref = symbol_ref.canonical_ref(self.symbol_db);
    // A binding linked to a symbol elsewhere (an import binding) is printed under that symbol's
    // name, not its own: renaming it would rename the other symbol.
    if canonical_ref != symbol_ref || self.canonical_names.contains_key(&canonical_ref) {
      return;
    }

    for count in 1u32.. {
      let name: CompactStr =
        concat_string!(original_name, "$", itoa::Buffer::new().format(count)).into();

      if self.resolver.contains(&name) {
        continue;
      }

      if has_binding(self.symbol_db, symbol_ref.owner, &name) {
        self.resolver.reserve(name);
        continue;
      }

      self.resolver.reserve(name.clone());
      self.canonical_names.insert(symbol_ref, name);
      return;
    }
  }

  #[inline]
  pub fn into_canonical_names(mut self) -> FxHashMap<SymbolRef, CompactStr> {
    for (symbol, var) in self.catch_var_name_groups {
      let canonical_var = self.symbol_db.canonical_ref_for(var);
      if let Some(name) = self.canonical_names.get(&canonical_var).cloned() {
        self.canonical_names.insert(symbol, name);
      }
    }
    self.canonical_names
  }
}

/// Returns true if any scope of the module, also the root scope, binds `name`.
fn has_binding(symbol_db: &SymbolRefDb, module_idx: ModuleIdx, name: &str) -> bool {
  let Some(db) = &symbol_db[module_idx] else {
    return false;
  };
  db.ast_scopes.scoping().iter_bindings().any(|(_, bindings)| bindings.contains_key(name))
}

/// Returns the fixed names that the body of a module can print. A rewrite prints a fixed name that
/// the renamer cannot change, and the name must resolve to a host or language binding. The chunk
/// reserves these names at its top level, and
/// `NestedScopeRenamer::rename_bindings_shadowing_fixed_names` keeps them off the inner bindings
/// of the module. Each entry tells which module contents cause the rewrite. See
/// internal-docs/renaming/design.md.
pub fn fixed_names_in_module_body(
  module: &NormalModule,
  link_output: &LinkStageOutput,
  output_format: OutputFormat,
  generated_code_symbols: bool,
) -> Vec<&'static str> {
  let stmt_infos = &link_output.stmt_infos[module.idx];
  let mut names = vec![];
  let has_static_dynamic_import = module.import_records.iter().any(|rec| rec.kind.is_dynamic());
  // A lowered `import()`: `Promise.resolve().then(...)`, and `Object.freeze(...)` for a dead one.
  // Under CommonJS output even an `import(expr)` without an import record is lowered.
  if has_static_dynamic_import
    || stmt_infos
      .iter()
      .any(|stmt_info| stmt_info.meta.contains(StmtInfoMeta::NonStaticDynamicImport))
  {
    names.extend(["Promise", "Object"]);
  }
  // A lowered CommonJS `import()` of a default-only chunk prints
  // `Object.defineProperty(..., Symbol.toStringTag, { value: "Module" })`.
  if matches!(output_format, OutputFormat::Cjs)
    && generated_code_symbols
    && has_static_dynamic_import
  {
    names.push("Symbol");
  }
  // `import.source()` of a module with no source: `Promise.reject(new SyntaxError(...))`.
  // See internal-docs/source-phase-imports/implementation.md.
  if module
    .import_records
    .iter()
    .any(|rec| rec.kind.is_dynamic() && rec.is_source_phase() && rec.resolved_module.is_none())
  {
    names.push("SyntaxError");
  }
  // Lowered deferred namespace writes: `throw new TypeError(...)` and `new Proxy(...)`.
  // See internal-docs/import-defer/implementation.md.
  if !link_output.metas[module.idx].deferred_namespace_writes.is_empty() {
    names.extend(["TypeError", "Proxy"]);
  }
  // `import.meta.ROLLDOWN_FILE_URL_*`: `new URL(...)`.
  if !module.ecma_view.rolldown_file_url_references.is_empty() {
    names.push("URL");
  }
  // CommonJS output: `require(...)` for external imports, a lowered `import()` and the
  // `import.meta.url` polyfill (`require("url").pathToFileURL(__filename).href`), and
  // `__filename`/`__dirname` for `import.meta.filename`/`import.meta.dirname`.
  if matches!(output_format, OutputFormat::Cjs) {
    names.extend(["require", "__filename", "__dirname"]);
  }
  names
}

/// Returns the fixed parameters of the CJS closure of a module, in the order that the runtime
/// passes them: `exports`, then `module`. After them, the closure takes the `this` binding of the
/// module (`EcmaView::cjs_this_ref`), which gets its name from the renamer. A parameter can
/// capture a reference that the finalizer prints inside the closure, so the chunk reserves these
/// names at its top level. See internal-docs/renaming/design.md.
pub fn cjs_wrapper_fixed_params(module: &NormalModule) -> &'static [&'static str] {
  if module.cjs_this_ref.is_some() || module.ast_usage.contains(EcmaModuleAstUsage::ModuleRef) {
    &["exports", "module"]
  } else if module.ast_usage.intersects(EcmaModuleAstUsage::ModuleOrExports) {
    &["exports"]
  } else {
    &[]
  }
}

/// The context of the passes that rename the inner bindings of one module that would capture a
/// reference.
///
/// The inner scopes of a module are its nested scopes, and also its root scope if the module is
/// CJS-wrapped (see [`InnerBindingNames`]). Generated references resolve to synthesized top-level
/// bindings, and these never have the name of an inner binding. Thus the passes check only the
/// references that the source contains.
pub struct NestedScopeRenamer<'a, 'r> {
  pub module_idx: ModuleIdx,
  pub module: &'a NormalModule,
  pub db: &'a SymbolRefDbForModule,
  pub scoping: &'a Scoping,
  pub link_output: &'a LinkStageOutput,
  pub renamer: &'r mut Renamer<'a>,
}

impl NestedScopeRenamer<'_, '_> {
  /// Whether the root scope of this module is an inner scope. This is true for a CJS-wrapped
  /// module, because the finalizer prints its top-level statements inside its CJS closure. The
  /// root scope of any other module is the top level of the chunk, and
  /// `Renamer::add_symbol_in_root_scope` already gave names to its bindings.
  fn root_scope_is_inner(&self) -> bool {
    matches!(self.link_output.metas[self.module_idx].wrap_kind(), WrapKind::Cjs)
  }

  /// Rename the inner bindings with the name `name` on the path from a reference up to the top
  /// level. Do not rename `target`, the binding that the reference resolves to in the source.
  fn rename_bindings_on_path(
    &mut self,
    reference_scope: ScopeId,
    name: Ident<'_>,
    target: SymbolId,
    printed_symbol: SymbolRef,
  ) {
    let scoping = self.scoping;
    let root_scope_id = scoping.root_scope_id();
    let root_scope_is_inner = self.root_scope_is_inner();
    let group_name = (printed_symbol.owner == self.module_idx
      && self.renamer.catch_var_name_groups.contains_key(&printed_symbol))
    .then(|| scoping.symbol_ident(printed_symbol.symbol));
    for scope_id in scoping.scope_ancestors(reference_scope) {
      if scope_id == root_scope_id && !root_scope_is_inner {
        break;
      }
      let binding = scoping.get_binding(scope_id, name).or_else(|| {
        let binding = scoping.get_binding(scope_id, group_name?)?;
        self
          .renamer
          .get_canonical_name((self.module_idx, binding).into())
          .is_some_and(|printed_name| printed_name.as_str() == name.as_str())
          .then_some(binding)
      });
      if let Some(binding) = binding
        && binding != target
      {
        self.renamer.rename_inner_binding(
          (self.module_idx, binding).into(),
          scoping.symbol_name(binding),
          root_scope_is_inner,
        );
      }
    }
  }

  /// Rename the inner bindings that would capture a reference to a member of a star import.
  ///
  /// If code inside a function reads a member of a star import (for example `ns.foo`), a nested
  /// binding can capture that reference. Then this pass renames the nested binding.
  ///
  /// # Example (`argument-treeshaking-parameter-conflict`)
  ///
  /// ```js
  /// // dep.js
  /// export const mutate = () => value++;
  ///
  /// // main.js
  /// import * as dep from './dep';
  /// function test(mutate) {    // The parameter `mutate` would capture `dep.mutate`.
  ///   dep.mutate('hello');     // The bundle prints this call as `mutate("hello")`.
  /// }
  /// ```
  ///
  /// Output:
  /// ```js
  /// const mutate = () => value++;
  /// function test(mutate$1) {  // The pass renames the parameter.
  ///   mutate("hello");         // The call reads the top-level `mutate`.
  /// }
  /// ```
  pub fn rename_bindings_shadowing_star_imports(&mut self) {
    for member_expr_ref in
      self.link_output.metas[self.module_idx].resolved_member_expr_refs.values()
    {
      let Some(reference_id) = member_expr_ref.reference_id else {
        continue;
      };
      let current_reference = self.scoping.get_reference(reference_id);
      let Some(symbol) = current_reference.symbol_id() else {
        continue;
      };
      let Some(resolved_symbol) = member_expr_ref.resolved else {
        continue;
      };

      // Only check for shadowing if the symbol was processed by the renamer
      // (i.e. it has a canonical name entry and is rendered at the chunk's root scope).
      let Some((printed_symbol, printed_name)) = self.renamer.printed_binding(resolved_symbol)
      else {
        continue;
      };

      self.rename_bindings_on_path(
        current_reference.scope_id(),
        Ident::from(printed_name.as_str()),
        symbol,
        printed_symbol,
      );
    }
  }

  /// Rename the inner bindings that would capture a reference to a renamed named import.
  ///
  /// A top-level conflict can rename a named import. If a nested binding has the new name of the
  /// import, the reference resolves to that binding. Thus this pass renames the nested binding.
  ///
  /// # Example (`basic_scoped`)
  ///
  /// ```js
  /// // a.js
  /// export const a = 'a.js';
  ///
  /// // main.js
  /// import { a as aJs } from './a';
  /// const a = 'main.js';       // This binding keeps `a`, so the import becomes `a$1`.
  /// function foo(a$1) {        // This parameter would capture the reference to `aJs`.
  ///   return [a$1, a, aJs];
  /// }
  /// ```
  ///
  /// Output:
  /// ```js
  /// const a$1 = "a.js";        // The import gets the name `a$1`.
  /// const a = "main.js";
  /// function foo(a$1$1) {      // The pass renames the parameter.
  ///   return [a$1$1, a, a$1];  // `aJs` resolves to `a$1`.
  /// }
  /// ```
  ///
  /// The pass checks the name that the finalizer prints. The finalizer prints an import that the
  /// code reads through a namespace binding as `node_path.join` (an external under CJS output). A
  /// local with the name of the namespace can capture it, also in a module that does not import
  /// the external.
  pub fn rename_bindings_shadowing_named_imports(&mut self) {
    for (symbol_ref, _named_import) in &self.module.named_imports {
      if self.db.is_facade_symbol(symbol_ref.symbol) {
        continue;
      }

      // Only check for shadowing if the symbol was processed by the renamer
      // (i.e. it has a canonical name entry and is rendered at the chunk's root scope).
      let Some((printed_symbol, printed_name)) = self.renamer.printed_binding(*symbol_ref) else {
        continue;
      };

      let printed_name = Ident::from(printed_name.as_str());
      let scoping = self.scoping;
      for reference in scoping.get_resolved_references(symbol_ref.symbol) {
        self.rename_bindings_on_path(
          reference.scope_id(),
          printed_name,
          symbol_ref.symbol,
          printed_symbol,
        );
      }
    }
  }

  /// Rename the inner bindings that have a fixed name that the body of this module can print
  /// (`fixed_names_in_module_body`). Then each printed fixed name resolves to its host or language
  /// binding.
  ///
  /// A `var` binding is hoisted. Thus it shadows also a name that the finalizer prints inside its
  /// own initializer:
  ///
  /// ```js
  /// // The input. emscripten makes this code with `-s EXPORT_ES6=1 -s ENVIRONMENT='node'`.
  /// function init() {
  ///   var require = createRequire(import.meta.url);
  ///   return require("node:path").sep;
  /// }
  /// ```
  ///
  /// Without a rename, the CommonJS polyfill for `import.meta.url` resolves to the local, which is
  /// still undefined. The module then throws `require is not a function` on the first call:
  ///
  /// ```js
  /// var require = createRequire(require("url").pathToFileURL(__filename).href);
  /// ```
  pub fn rename_bindings_shadowing_fixed_names(
    &mut self,
    output_format: OutputFormat,
    generated_code_symbols: bool,
  ) {
    let fixed_names = fixed_names_in_module_body(
      self.module,
      self.link_output,
      output_format,
      generated_code_symbols,
    );
    if fixed_names.is_empty() {
      return;
    }
    let root_scope_id = self.scoping.root_scope_id();
    let root_scope_is_inner = self.root_scope_is_inner();
    for (scope_id, bindings) in self.scoping.iter_bindings() {
      let is_root = scope_id == root_scope_id;
      // `Renamer::new` reserved the fixed names at the top level.
      if is_root && !root_scope_is_inner {
        continue;
      }
      for (&name, symbol_id) in bindings {
        if !fixed_names.contains(&name.as_str()) {
          continue;
        }
        let symbol_ref = (self.module_idx, *symbol_id).into();
        self.renamer.rename_inner_binding(symbol_ref, name.as_str(), root_scope_is_inner);
      }
    }
  }
}

#[test]
fn synthesized_names_avoid_keywords_and_globals() {
  let symbols = SymbolRefDb::new();
  let mut renamer =
    Renamer::with_capacity(&symbols, OutputFormat::Esm, InnerBindingNames::new(vec![]), 0);
  for name in ["class", "Infinity", "NaN", "globalThis", "undefined", "Object", "Promise"] {
    assert_ne!(renamer.create_conflictless_name(name).as_str(), name);
  }
  assert_eq!(renamer.create_conflictless_name("value").as_str(), "value");
}
