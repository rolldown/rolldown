use oxc::{
  ast::{
    AstKind,
    ast::{
      self, BindingPattern, Declaration, ExportDefaultDeclarationKind, Expression,
      IdentifierReference, Program, Statement, VariableDeclarationKind,
    },
  },
  ast_visit::VisitJs,
  semantic::{ReferenceId, ScopeFlags, SymbolId},
};
use oxc_ecmascript::{
  GlobalContext,
  side_effects::{MayHaveSideEffectsContext, PropertyReadSideEffects},
};
use oxc_index::IndexVec;
use rolldown_common::{
  AstScopes, EcmaViewMeta, ExportsKind, FlatOptions, IndexModules, ModuleIdx, ModuleType,
  NormalModule, NormalizedBundlerOptions, PropertyWriteSideEffects, StmtInfoIdx, SymbolRef,
  SymbolRefDb, WrapKind, bundler_options::PropertyReadSideEffects as ReadOption,
  side_effects::DeterminedSideEffects,
};
use rustc_hash::{FxHashMap, FxHashSet};

use super::collect;
use crate::{
  stages::link_stage::refine_stmt_side_effects::ImportCycles,
  type_alias::IndexStmtInfos,
  types::linking_metadata::{LinkingMetadata, LinkingMetadataVec},
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DeclKind {
  Var,
  Let,
  Const,
  Function,
  Class,
  /// `export default <expression>`: a hidden `const`.
  Default,
  /// A binding that the analysis does not track: a `using` declaration.
  Other,
}

#[derive(Debug, Clone, Copy)]
pub enum Init<'a> {
  None,
  Expr(&'a Expression<'a>),
  Function(&'a ast::Function<'a>),
  Class(&'a ast::Class<'a>),
  /// A binding inside a destructuring pattern, with the initializer that the pattern
  /// destructures.
  Pattern(&'a Expression<'a>, &'a BindingPattern<'a>),
}

/// The top-level declaration of a binding.
#[derive(Debug, Clone, Copy)]
pub struct Decl<'a> {
  pub stmt: StmtInfoIdx,
  pub kind: DeclKind,
  pub init: Init<'a>,
  /// The binding has exactly one declaration.
  pub unique: bool,
}

/// Per-module facts that do not change during the analysis.
pub struct ModuleFacts<'a> {
  pub idx: ModuleIdx,
  pub module: &'a NormalModule,
  pub program: &'a Program<'a>,
  pub scopes: &'a AstScopes,
  pub decls: FxHashMap<SymbolId, Decl<'a>>,
  /// The function that a hoisted top-level function declaration statement declares.
  pub hoisted_fns: FxHashMap<StmtInfoIdx, SymbolId>,
  /// The bindings that a top-level `let`, `const`, or class declaration declares, when the
  /// declaration runs no code (see `collect::creates_only`). Each function in it runs only
  /// through a read of one of these bindings.
  pub holders: FxHashMap<StmtInfoIdx, Vec<SymbolId>>,
  /// For each top-level function and each binding in `holders`, the first top-level statement
  /// that can call it or a function that it holds. The statement refers to it, or to a function
  /// that refers to it. A function that no statement reaches runs only after the module
  /// finished, if the module is not in a cycle.
  pub fn_first_reached: FxHashMap<SymbolId, StmtInfoIdx>,
  /// The module is in a static-import cycle, which includes a cycle with itself.
  pub in_cycle: bool,
  /// `Env::cycle_first_reached` has the entries of the cycle of the module: the analysis covers
  /// each module of the cycle, and none of them has a direct `eval`.
  pub cycle_reaches_known: bool,
}

impl<'a> ModuleFacts<'a> {
  /// The top-level statement for a statement-info index, if the index maps to the AST.
  pub fn stmt(&self, stmt_idx: StmtInfoIdx) -> Option<&'a Statement<'a>> {
    stmt_idx.index().checked_sub(1).and_then(|idx| self.program.body.get(idx))
  }

  pub fn is_named_import(&self, symbol_id: SymbolId) -> bool {
    self.module.named_imports.contains_key(&SymbolRef::from((self.idx, symbol_id)))
  }
}

/// The inputs of the analysis. None of them change during the analysis.
pub struct Env<'a> {
  pub modules: &'a IndexModules,
  pub symbols: &'a SymbolRefDb,
  pub stmt_infos: &'a IndexStmtInfos,
  pub metas: &'a LinkingMetadataVec,
  pub options: &'a NormalizedBundlerOptions,
  pub flat_options: FlatOptions,
  /// `treeshake.propertyReadSideEffects: 'always'`: every property read that does not resolve to
  /// an export of a namespace has an effect, like in rollup.
  pub property_reads_always: bool,
  /// `treeshake.tryCatchDeoptimization`: a catching `try` block keeps its code, and so does an
  /// argument that it can call. See internal-docs/advanced-tree-shaking/design.md.
  pub try_catch_deoptimization: bool,
  /// With `treeshake.propertyWriteSideEffects: false`, the top-level statements of analyzed
  /// modules that the inclusion engine includes only when it includes the written binding. The
  /// sweep never checks them, so each pass applies their write deopts.
  pub gated_writes: Vec<(ModuleIdx, StmtInfoIdx)>,
  pub(in crate::stages::link_stage) import_cycles: &'a ImportCycles,
  /// `None` for modules that the analysis does not cover.
  pub facts: IndexVec<ModuleIdx, Option<ModuleFacts<'a>>>,
  /// For each top-level function and holder binding of a module in an import cycle, the first
  /// top-level statement of each module of the cycle that can call it. Only for a cycle whose
  /// modules have `cycle_reaches_known`. See `compute_cycle_first_reached`.
  pub cycle_first_reached: FxHashMap<SymbolRef, Vec<(ModuleIdx, StmtInfoIdx)>>,
}

impl<'a> Env<'a> {
  #[expect(clippy::too_many_arguments)]
  pub(in crate::stages::link_stage) fn new(
    modules: &'a IndexModules,
    ast_table: &'a mut crate::type_alias::IndexEcmaAst,
    symbols: &'a SymbolRefDb,
    stmt_infos: &'a IndexStmtInfos,
    metas: &'a LinkingMetadataVec,
    options: &'a NormalizedBundlerOptions,
    flat_options: FlatOptions,
    import_cycles: &'a ImportCycles,
    runtime_idx: ModuleIdx,
  ) -> Self {
    let mut facts: IndexVec<ModuleIdx, Option<ModuleFacts<'a>>> = modules
      .iter()
      .zip(ast_table.iter_mut())
      .map(|(module, ast)| {
        let module = module.as_normal()?;
        let meta = &metas[module.idx];
        let analyzable = module.idx != runtime_idx
          && matches!(module.exports_kind, ExportsKind::Esm | ExportsKind::None)
          && matches!(meta.wrap_kind(), WrapKind::None | WrapKind::Esm)
          && !meta.wrapped_by_import_defer
          && matches!(
            module.module_type,
            ModuleType::Js | ModuleType::Jsx | ModuleType::Ts | ModuleType::Tsx
          )
          && !module.meta.contains(EcmaViewMeta::HasLazyExport)
          && !matches!(module.side_effects, DeterminedSideEffects::NoTreeshake);
        if !analyzable {
          return None;
        }
        let program = ast.as_mut()?.program();
        let scopes = &symbols[module.idx].as_ref()?.ast_scopes;
        let in_cycle = import_cycles.is_in_cycle(modules, module.idx)
          || module
            .import_records
            .iter()
            .any(|record| record.kind.is_static() && record.resolved_module == Some(module.idx));
        Some(build_module_facts(module, program, scopes, in_cycle))
      })
      .collect();
    let cycle_first_reached =
      compute_cycle_reaches(modules, symbols, metas, import_cycles, &mut facts);
    let property_reads_always =
      matches!(options.treeshake.property_read_side_effects(), ReadOption::Always);
    let mut gated_writes = Vec::new();
    if matches!(options.treeshake.property_write_side_effects(), PropertyWriteSideEffects::False) {
      for module in facts.iter().flatten() {
        gated_writes
          .extend(stmt_infos[module.idx].referenced_stmts().map(|stmt_idx| (module.idx, stmt_idx)));
      }
      gated_writes.sort_unstable();
      gated_writes.dedup();
    }
    Self {
      modules,
      symbols,
      stmt_infos,
      metas,
      options,
      flat_options,
      property_reads_always,
      try_catch_deoptimization: options.treeshake.try_catch_deoptimization(),
      gated_writes,
      import_cycles,
      facts,
      cycle_first_reached,
    }
  }

  pub fn module(&self, idx: ModuleIdx) -> Option<&ModuleFacts<'a>> {
    self.facts.get(idx).and_then(Option::as_ref)
  }

  pub fn decl(&self, symbol_ref: SymbolRef) -> Option<Decl<'a>> {
    self.module(symbol_ref.owner)?.decls.get(&symbol_ref.symbol).copied()
  }

  pub fn canonical(&self, module: ModuleIdx, symbol_id: SymbolId) -> SymbolRef {
    self.symbols.canonical_ref_for((module, symbol_id).into())
  }

  pub fn annotations(&self) -> bool {
    !self.flat_options.ignore_annotations()
  }

  /// A `try` statement whose code the analysis keeps: its `catch` or `finally` discards a throw,
  /// and `treeshake.tryCatchDeoptimization` is on.
  pub fn is_catching_try(&self, try_stmt: &ast::TryStatement) -> bool {
    self.try_catch_deoptimization && collect::discards_throw(try_stmt)
  }

  /// The analyzed module whose namespace object `canonical` is.
  pub fn namespace_module(&self, canonical: SymbolRef) -> Option<ModuleIdx> {
    let facts = self.module(canonical.owner)?;
    (facts.module.namespace_object_ref == canonical).then_some(canonical.owner)
  }

  /// The canonical binding of the export `key` of `module`, if the namespace object has it.
  pub fn namespace_export(&self, module: ModuleIdx, key: &str) -> Option<SymbolRef> {
    let meta = &self.metas[module];
    match meta.sorted_and_non_ambiguous_resolved_exports.get(key) {
      Some(false) => {
        Some(self.symbols.canonical_ref_for(meta.resolved_exports.get(key)?.symbol_ref))
      }
      _ => None,
    }
  }

  /// Whether the namespace object of `module` has the export `key`. `None` when the answer
  /// depends on code that the analysis cannot see.
  pub fn namespace_has(&self, module: ModuleIdx, key: &str) -> Option<bool> {
    let meta = &self.metas[module];
    match meta.sorted_and_non_ambiguous_resolved_exports.get(key) {
      Some(false) => Some(true),
      Some(true) => None,
      None => {
        let unknown = key == "__esModule"
          || meta.has_dynamic_exports
          || meta.resolved_exports.contains_key(key)
          || !meta.shimmed_missing_exports.is_empty()
          || self.options.shim_missing_exports;
        (!unknown).then_some(false)
      }
    }
  }

  /// Whether a read of `binding` at `site` cannot see it uninitialized, so its value is the
  /// value of its initializer.
  pub fn is_init_safe(&self, site: Site, binding: SymbolRef, decl: &Decl<'a>) -> bool {
    if decl.kind == DeclKind::Function {
      // Function declarations initialize when the module instantiates.
      return true;
    }
    let Some(owner) = self.module(binding.owner) else {
      return false;
    };
    if site.module == binding.owner {
      if !site.in_function {
        return site.stmt > decl.stmt;
      }
      // A function created by a statement exists only after that statement ran. A hoisted
      // function exists from the start, so only a statement that reaches it, or a module in
      // the same cycle, can call it before the declaration ran. A function that a binding holds
      // runs only through the binding, so the same rule applies to it.
      let reached_after = |symbol_id: &SymbolId| {
        if owner.in_cycle {
          // A require() result can expose a function while the initializer is still running.
          // The cycle walk cannot see these calls. See internal-docs/advanced-tree-shaking/implementation.md.
          if self.metas[binding.owner].wrap_kind() == WrapKind::Esm {
            return false;
          }
          let function = SymbolRef::from((binding.owner, *symbol_id));
          self.is_cycle_reached_after(owner, function, owner.idx, true, Some(decl.stmt))
        } else {
          owner.fn_first_reached.get(symbol_id).is_none_or(|first| *first > decl.stmt)
        }
      };
      return match owner.hoisted_fns.get(&site.stmt) {
        Some(function) => reached_after(function),
        None => {
          site.stmt > decl.stmt
            || owner
              .holders
              .get(&site.stmt)
              .is_some_and(|holders| holders.iter().all(reached_after))
        }
      };
    }
    let Some(reader) = self.module(site.module) else {
      return false;
    };
    self.is_other_module_init_safe(site, reader, binding.owner, Some(decl.stmt))
  }

  /// Whether every binding of `owner`, a module that the analysis does not cover, is
  /// initialized when code at `site` runs. The same rule as for another analyzed module.
  pub fn is_foreign_init_safe(&self, site: Site, owner: ModuleIdx) -> bool {
    if self.modules[owner].as_normal().is_none() {
      // An external module runs before the modules that import it.
      return true;
    }
    let Some(reader) = self.module(site.module) else {
      return false;
    };
    self.is_other_module_init_safe(site, reader, owner, None)
  }

  /// Whether code of `reader` at `site` runs after the declaration at `decl_stmt` of `owner`,
  /// another module, ran. `None` stands for each declaration of `owner`. The order of two
  /// modules is known only when they are not in the same cycle: then `exec_order` tells which
  /// one finishes first. A function of the reader can run before the reader runs only if the
  /// reader is in a cycle and another module of the cycle calls it. A function that a statement
  /// creates exists only after the statement ran.
  fn is_other_module_init_safe(
    &self,
    site: Site,
    reader: &ModuleFacts<'a>,
    owner: ModuleIdx,
    decl_stmt: Option<StmtInfoIdx>,
  ) -> bool {
    let Some(owner_module) = self.modules[owner].as_normal() else {
      return true;
    };
    // A lazy initializer runs on demand. Its position in the bundle is not an initialization
    // guarantee. A static property read can still demand that key without knowing its value.
    if self.metas[owner].wrap_kind() == WrapKind::Esm {
      return false;
    }
    let same_cycle = self.import_cycles.same_cycle(self.modules, site.module, owner);
    // An external import of the owner can load the reader before the owner finishes.
    let owner_first = owner_module.exec_order < reader.module.exec_order
      && !same_cycle
      && !self.import_cycles.may_reach_external(self.modules, owner);
    if !site.in_function || !reader.in_cycle {
      return owner_first;
    }
    // A hoisted function or a function that a binding holds runs early only through a
    // statement of the cycle that reaches it. A call after the cycle finished needs the owner
    // to finish first: a module of the same cycle finishes with the reader.
    let reached_after = |symbol_id: &SymbolId| {
      let function = SymbolRef::from((site.module, *symbol_id));
      self.is_cycle_reached_after(reader, function, owner, same_cycle, decl_stmt)
    };
    match reader.hoisted_fns.get(&site.stmt) {
      Some(function) => (same_cycle || owner_first) && reached_after(function),
      None => {
        owner_first
          || (same_cycle
            && reader
              .holders
              .get(&site.stmt)
              .is_some_and(|holders| holders.iter().all(reached_after)))
      }
    }
  }

  /// Whether each statement of the cycle of `module` that can call `function`, a top-level
  /// function or holder binding of `module`, runs after the declaration at `decl_stmt` of
  /// `owner` ran. A statement of the owner must come after the declaration. A statement of
  /// another module needs an owner outside the cycle that finishes before that module runs. A
  /// function that no statement of the cycle reaches runs only after the cycle finished.
  fn is_cycle_reached_after(
    &self,
    module: &ModuleFacts<'a>,
    function: SymbolRef,
    owner: ModuleIdx,
    owner_in_cycle: bool,
    decl_stmt: Option<StmtInfoIdx>,
  ) -> bool {
    if !module.cycle_reaches_known {
      return false;
    }
    let Some(owner_exec) = self.modules[owner].as_normal().map(|owner| owner.exec_order) else {
      return true;
    };
    self.cycle_first_reached.get(&function).is_none_or(|reaches| {
      reaches.iter().all(|&(source, stmt)| {
        if source == owner {
          decl_stmt.is_some_and(|decl_stmt| stmt > decl_stmt)
        } else {
          !owner_in_cycle
            && self.module(source).is_some_and(|facts| owner_exec < facts.module.exec_order)
        }
      })
    })
  }
}

/// Where code runs: the top-level statement that contains it, and whether it is inside a
/// function body.
#[derive(Debug, Clone, Copy)]
pub struct Site {
  pub module: ModuleIdx,
  pub stmt: StmtInfoIdx,
  pub in_function: bool,
}

impl Site {
  pub fn in_function(self) -> Self {
    Self { in_function: true, ..self }
  }
}

fn build_module_facts<'a>(
  module: &'a NormalModule,
  program: &'a Program<'a>,
  scopes: &'a AstScopes,
  in_cycle: bool,
) -> ModuleFacts<'a> {
  let mut decls = FxHashMap::<SymbolId, Decl<'a>>::default();
  let mut hoisted_fns = FxHashMap::<StmtInfoIdx, SymbolId>::default();
  let mut holders = FxHashMap::<StmtInfoIdx, Vec<SymbolId>>::default();
  // The top-level `const` bindings of the statements before the current one whose value is a
  // primitive literal.
  let mut primitive_consts = FxHashSet::<SymbolId>::default();
  let scoping = scopes.scoping();
  let mut add = |symbol_id: Option<SymbolId>, stmt: StmtInfoIdx, kind: DeclKind, init: Init<'a>| {
    let Some(symbol_id) = symbol_id else {
      return;
    };
    let unique = scoping.symbol_redeclarations(symbol_id).is_empty();
    decls.entry(symbol_id).and_modify(|decl| decl.unique = false).or_insert(Decl {
      stmt,
      kind,
      init,
      unique,
    });
  };
  for (idx, stmt) in program.body.iter().enumerate() {
    let stmt_idx = StmtInfoIdx::from_usize(idx + 1);
    let is_primitive_ref = |ident: &IdentifierReference| {
      ident
        .reference_id
        .get()
        .and_then(|ref_id| scopes.symbol_id_for(ref_id))
        .is_some_and(|symbol_id| primitive_consts.contains(&symbol_id))
    };
    let decl = match stmt {
      Statement::ExportDeclaration(export) => Some(&export.declaration),
      match_declaration_stmt @ oxc::ast::match_declaration!(Statement) => {
        Some(match_declaration_stmt.to_declaration())
      }
      Statement::ExportDefaultDeclaration(export) => {
        match &export.declaration {
          ExportDefaultDeclarationKind::FunctionDeclaration(func) => {
            let symbol_id = func
              .id
              .as_ref()
              .and_then(|id| id.symbol_id.get())
              .unwrap_or(module.default_export_ref.symbol);
            add(Some(symbol_id), stmt_idx, DeclKind::Function, Init::Function(func));
            hoisted_fns.insert(stmt_idx, symbol_id);
          }
          ExportDefaultDeclarationKind::ClassDeclaration(class) => {
            let symbol_id = class
              .id
              .as_ref()
              .and_then(|id| id.symbol_id.get())
              .unwrap_or(module.default_export_ref.symbol);
            add(Some(symbol_id), stmt_idx, DeclKind::Class, Init::Class(class));
            if collect::class_creates_only(class, &is_primitive_ref) {
              holders.insert(stmt_idx, vec![symbol_id]);
            }
          }
          ExportDefaultDeclarationKind::TSInterfaceDeclaration(_) => {}
          // The scanner can make the default export the local binding itself (see
          // `scan_export_default_decl`). Then this statement declares nothing new.
          ExportDefaultDeclarationKind::Identifier(id)
            if id
              .reference_id
              .get()
              .and_then(|ref_id| scoping.get_reference(ref_id).symbol_id())
              == Some(module.default_export_ref.symbol) => {}
          expr => add(
            Some(module.default_export_ref.symbol),
            stmt_idx,
            DeclKind::Default,
            Init::Expr(expr.to_expression()),
          ),
        }
        None
      }
      _ => None,
    };
    let Some(decl) = decl else {
      continue;
    };
    match decl {
      Declaration::VariableDeclaration(var_decl) => {
        let kind = match var_decl.kind {
          VariableDeclarationKind::Var => DeclKind::Var,
          VariableDeclarationKind::Let => DeclKind::Let,
          VariableDeclarationKind::Const => DeclKind::Const,
          VariableDeclarationKind::Using | VariableDeclarationKind::AwaitUsing => DeclKind::Other,
        };
        let held = matches!(kind, DeclKind::Let | DeclKind::Const)
          .then(|| {
            var_decl
              .declarations
              .iter()
              .map(|declarator| match (&declarator.id, &declarator.init) {
                (BindingPattern::BindingIdentifier(id), Some(init))
                  if collect::creates_only(init, &is_primitive_ref) =>
                {
                  id.symbol_id.get()
                }
                _ => None,
              })
              .collect::<Option<Vec<_>>>()
          })
          .flatten();
        if let Some(held) = held {
          holders.insert(stmt_idx, held);
        }
        if kind == DeclKind::Const {
          for declarator in &var_decl.declarations {
            if let (BindingPattern::BindingIdentifier(id), Some(init)) =
              (&declarator.id, &declarator.init)
              && is_primitive_literal(init)
              && let Some(symbol_id) = id.symbol_id.get()
            {
              primitive_consts.insert(symbol_id);
            }
          }
        }
        for declarator in &var_decl.declarations {
          match &declarator.id {
            BindingPattern::BindingIdentifier(id) => add(
              id.symbol_id.get(),
              stmt_idx,
              kind,
              declarator.init.as_ref().map_or(Init::None, Init::Expr),
            ),
            pattern => {
              let init = match &declarator.init {
                Some(init) if kind != DeclKind::Other => Init::Pattern(init, pattern),
                _ => Init::None,
              };
              for id in pattern.get_binding_identifiers() {
                add(id.symbol_id.get(), stmt_idx, kind, init);
              }
            }
          }
        }
      }
      Declaration::FunctionDeclaration(func) => {
        if let Some(symbol_id) = func.id.as_ref().and_then(|id| id.symbol_id.get()) {
          add(Some(symbol_id), stmt_idx, DeclKind::Function, Init::Function(func));
          hoisted_fns.insert(stmt_idx, symbol_id);
        }
      }
      Declaration::ClassDeclaration(class) => {
        if let Some(id) = &class.id {
          add(id.symbol_id.get(), stmt_idx, DeclKind::Class, Init::Class(class));
          if let Some(symbol_id) = id.symbol_id.get()
            && collect::class_creates_only(class, &is_primitive_ref)
          {
            holders.insert(stmt_idx, vec![symbol_id]);
          }
        }
      }
      _ => {}
    }
  }
  let fn_first_reached = compute_fn_first_reached(program, scopes, &decls, &hoisted_fns, &holders);
  ModuleFacts {
    idx: module.idx,
    module,
    program,
    scopes,
    decls,
    hoisted_fns,
    holders,
    fn_first_reached,
    in_cycle,
    cycle_reaches_known: false,
  }
}

/// Whether `expr` is a literal of a primitive. A `const` with such a value converts to a
/// property key with no code, so a class or an object literal can use it as a computed key and
/// still hold its functions (see `collect::creates_only`).
fn is_primitive_literal(expr: &Expression) -> bool {
  matches!(
    expr.without_parentheses(),
    Expression::StringLiteral(_)
      | Expression::NumericLiteral(_)
      | Expression::BigIntLiteral(_)
      | Expression::BooleanLiteral(_)
      | Expression::NullLiteral(_)
  )
}

/// For each top-level function and holder binding, the first statement that refers to it,
/// directly or through the code of other top-level functions and holder bindings. Hoisted
/// function declarations and the declarations of holder bindings run no code, so they reach
/// nothing by themselves. A statement that only lists exports calls nothing.
fn compute_fn_first_reached<'a>(
  program: &'a Program<'a>,
  scopes: &AstScopes,
  decls: &FxHashMap<SymbolId, Decl<'a>>,
  hoisted_fns: &FxHashMap<StmtInfoIdx, SymbolId>,
  holders: &FxHashMap<StmtInfoIdx, Vec<SymbolId>>,
) -> FxHashMap<SymbolId, StmtInfoIdx> {
  struct FnRefs<'s, 'a> {
    scopes: &'s AstScopes,
    functions: &'s FxHashMap<SymbolId, Init<'a>>,
    found: Vec<SymbolId>,
  }

  impl<'v> VisitJs<'v> for FnRefs<'_, '_> {
    fn enter_node(&mut self, kind: AstKind<'v>) {
      if let AstKind::IdentifierReference(ident) = kind
        && let Some(symbol_id) =
          ident.reference_id.get().and_then(|ref_id| self.scopes.symbol_id_for(ref_id))
        && self.functions.contains_key(&symbol_id)
      {
        self.found.push(symbol_id);
      }
    }
  }

  let functions: FxHashMap<SymbolId, Init<'a>> = decls
    .iter()
    .filter_map(|(symbol_id, decl)| match decl.init {
      Init::Function(_) if decl.kind == DeclKind::Function => Some((*symbol_id, decl.init)),
      _ => None,
    })
    .chain(
      holders
        .values()
        .flatten()
        .filter_map(|symbol_id| Some((*symbol_id, decls.get(symbol_id)?.init))),
    )
    .collect();
  let mut first_reached = FxHashMap::default();
  if functions.is_empty() {
    return first_reached;
  }
  let mut finder = FnRefs { scopes, functions: &functions, found: Vec::new() };
  for (idx, stmt) in program.body.iter().enumerate() {
    let stmt_idx = StmtInfoIdx::from_usize(idx + 1);
    if hoisted_fns.contains_key(&stmt_idx)
      || holders.contains_key(&stmt_idx)
      || lists_exports_only(stmt)
    {
      continue;
    }
    finder.visit_statement(stmt);
    while let Some(symbol_id) = finder.found.pop() {
      if first_reached.contains_key(&symbol_id) {
        continue;
      }
      first_reached.insert(symbol_id, stmt_idx);
      match functions.get(&symbol_id) {
        Some(Init::Function(func)) => {
          finder.visit_function(func, oxc::semantic::ScopeFlags::Function);
        }
        Some(Init::Expr(expr)) => finder.visit_expression(expr),
        Some(Init::Class(class)) => finder.visit_class(class),
        _ => {}
      }
    }
  }
  first_reached
}

/// Group the modules of each static-import cycle, and compute the cycle reaches of each cycle
/// that the analysis covers: the analysis covers each of its modules, and none of them has a
/// direct `eval`, which can call a function by its name. Then set `cycle_reaches_known` on its
/// modules.
fn compute_cycle_reaches(
  modules: &IndexModules,
  symbols: &SymbolRefDb,
  metas: &LinkingMetadataVec,
  import_cycles: &ImportCycles,
  facts: &mut IndexVec<ModuleIdx, Option<ModuleFacts<'_>>>,
) -> FxHashMap<SymbolRef, Vec<(ModuleIdx, StmtInfoIdx)>> {
  let mut cycles = rolldown_utils::indexmap::FxIndexMap::<ModuleIdx, Vec<ModuleIdx>>::default();
  for module in modules {
    let idx = module.idx();
    let in_cycle = facts[idx]
      .as_ref()
      .map_or_else(|| import_cycles.is_in_cycle(modules, idx), |facts| facts.in_cycle);
    if in_cycle {
      cycles.entry(import_cycles.component(modules, idx)).or_default().push(idx);
    }
  }
  let mut reaches = FxHashMap::default();
  for members in cycles.values() {
    let covered = members
      .iter()
      .all(|idx| facts[*idx].as_ref().is_some_and(|facts| !facts.module.meta.has_eval()));
    if !covered {
      continue;
    }
    compute_cycle_first_reached(facts, members, symbols, metas, &mut reaches);
    for idx in members {
      if let Some(facts) = facts[*idx].as_mut() {
        facts.cycle_reaches_known = true;
      }
    }
  }
  reaches
}

/// For each top-level function and holder binding of the modules of one cycle, the first
/// top-level statement of each module of the cycle that refers to it, directly or through the
/// code of other such functions and holders, also across modules. A reference to a namespace
/// object reaches each export of its module. Like `compute_fn_first_reached`, hoisted function
/// declarations, the declarations of holder bindings, and import or export lists reach nothing.
///
/// Another module can call a function of the cycle only after it imports the module of the
/// function. A module outside the cycle that imports it runs after the whole cycle, so only the
/// top-level code of the cycle can call such a function before the cycle finished. See
/// internal-docs/advanced-tree-shaking/design.md, principle 8.
fn compute_cycle_first_reached<'a>(
  facts: &IndexVec<ModuleIdx, Option<ModuleFacts<'a>>>,
  members: &[ModuleIdx],
  symbols: &SymbolRefDb,
  metas: &LinkingMetadataVec,
  reaches: &mut FxHashMap<SymbolRef, Vec<(ModuleIdx, StmtInfoIdx)>>,
) {
  let mut functions = FxHashMap::<SymbolRef, Init<'a>>::default();
  for idx in members {
    let Some(module) = facts[*idx].as_ref() else {
      continue;
    };
    for (symbol_id, decl) in &module.decls {
      if decl.kind == DeclKind::Function && matches!(decl.init, Init::Function(_)) {
        functions.insert(SymbolRef::from((*idx, *symbol_id)), decl.init);
      }
    }
    for symbol_id in module.holders.values().flatten() {
      if let Some(decl) = module.decls.get(symbol_id) {
        functions.insert(SymbolRef::from((*idx, *symbol_id)), decl.init);
      }
    }
  }
  if functions.is_empty() {
    return;
  }
  let mut visitor = CycleRefs {
    facts,
    symbols,
    metas,
    functions: &functions,
    module: members[0],
    found: Vec::new(),
  };
  // The references in the code of each function, collected the first time a statement reaches
  // it.
  let mut refs_of = FxHashMap::<SymbolRef, Vec<SymbolRef>>::default();
  for idx in members {
    let Some(module) = facts[*idx].as_ref() else {
      continue;
    };
    let mut reached = FxHashSet::<SymbolRef>::default();
    for (index, stmt) in module.program.body.iter().enumerate() {
      let stmt_idx = StmtInfoIdx::from_usize(index + 1);
      if module.hoisted_fns.contains_key(&stmt_idx)
        || module.holders.contains_key(&stmt_idx)
        || lists_exports_only(stmt)
      {
        continue;
      }
      visitor.module = *idx;
      visitor.visit_statement(stmt);
      let mut work = std::mem::take(&mut visitor.found);
      while let Some(function) = work.pop() {
        if !reached.insert(function) {
          continue;
        }
        reaches.entry(function).or_default().push((*idx, stmt_idx));
        let refs = refs_of.entry(function).or_insert_with(|| {
          visitor.module = function.owner;
          match functions[&function] {
            Init::Function(func) => visitor.visit_function(func, ScopeFlags::Function),
            Init::Expr(expr) => visitor.visit_expression(expr),
            Init::Class(class) => visitor.visit_class(class),
            Init::None | Init::Pattern(..) => {}
          }
          std::mem::take(&mut visitor.found)
        });
        work.extend(refs.iter().copied());
      }
    }
  }
}

/// Collects the references to the functions and holder bindings of a cycle in the code of
/// `module`.
struct CycleRefs<'s, 'a> {
  facts: &'s IndexVec<ModuleIdx, Option<ModuleFacts<'a>>>,
  symbols: &'s SymbolRefDb,
  metas: &'s LinkingMetadataVec,
  functions: &'s FxHashMap<SymbolRef, Init<'a>>,
  /// The module of the code that the visitor visits.
  module: ModuleIdx,
  found: Vec<SymbolRef>,
}

impl<'v> VisitJs<'v> for CycleRefs<'_, '_> {
  fn enter_node(&mut self, kind: AstKind<'v>) {
    let AstKind::IdentifierReference(ident) = kind else {
      return;
    };
    let Some(facts) = self.facts[self.module].as_ref() else {
      return;
    };
    let Some(symbol_id) =
      ident.reference_id.get().and_then(|ref_id| facts.scopes.symbol_id_for(ref_id))
    else {
      return;
    };
    let canonical = self.symbols.canonical_ref_for((self.module, symbol_id).into());
    if self.functions.contains_key(&canonical) {
      self.found.push(canonical);
      return;
    }
    let is_namespace = self
      .facts
      .get(canonical.owner)
      .and_then(Option::as_ref)
      .is_some_and(|owner| owner.module.namespace_object_ref == canonical);
    if is_namespace {
      let meta: &LinkingMetadata = &self.metas[canonical.owner];
      for export in meta.resolved_exports.values() {
        let target = self.symbols.canonical_ref_for(export.symbol_ref);
        if self.functions.contains_key(&target) {
          self.found.push(target);
        }
      }
    }
  }
}

/// A statement that only lists imports or exports runs no code.
fn lists_exports_only(stmt: &Statement) -> bool {
  matches!(
    stmt,
    Statement::ImportDeclaration(_)
      | Statement::ExportAllDeclaration(_)
      | Statement::ExportNamedDeclaration(_)
      | Statement::ExportFromDeclaration(_)
  )
}

/// The oxc side-effect context for fallback checks in one module. It knows nothing about the
/// facts of the analysis, so its answers are conservative.
pub struct OxcCtx<'s, 'a> {
  pub env: &'s Env<'a>,
  pub facts: &'s ModuleFacts<'a>,
}

impl<'ast> GlobalContext<'ast> for OxcCtx<'_, '_> {
  fn is_global_reference(&self, reference: &IdentifierReference<'ast>) -> bool {
    reference.reference_id.get().is_some_and(|ref_id| self.facts.scopes.is_unresolved(ref_id))
  }

  fn get_constant_value_for_reference_id(
    &self,
    _reference_id: ReferenceId,
  ) -> Option<oxc_ecmascript::ConstantValue<'ast>> {
    None
  }
}

impl MayHaveSideEffectsContext<'_> for OxcCtx<'_, '_> {
  fn engine_targets(&self) -> Option<&oxc::transformer::EngineTargets> {
    Some(&self.env.options.transform_options.target)
  }

  fn annotations(&self) -> bool {
    self.env.annotations()
  }

  fn manual_pure_functions(&self, callee: &Expression) -> bool {
    is_manual_pure(self.env, callee)
  }

  fn property_read_side_effects(&self) -> PropertyReadSideEffects {
    if self.env.flat_options.property_read_side_effects() {
      PropertyReadSideEffects::All
    } else {
      PropertyReadSideEffects::None
    }
  }

  fn unknown_global_side_effects(&self) -> bool {
    self.env.options.treeshake.unknown_global_side_effects()
  }

  fn property_write_side_effects(&self) -> bool {
    // The analysis decides writes itself. A write that oxc calls free would skip a deopt.
    true
  }
}

/// Whether `callee` matches `treeshake.manualPureFunctions`.
pub fn is_manual_pure(env: &Env, callee: &Expression) -> bool {
  let Some(names) = env.options.treeshake.manual_pure_functions() else {
    return false;
  };
  let mut expr = callee;
  loop {
    match expr.get_inner_expression() {
      Expression::Identifier(ident) => return names.contains(ident.name.as_str()),
      Expression::StaticMemberExpression(member) => expr = &member.object,
      Expression::ComputedMemberExpression(member) => expr = &member.object,
      Expression::CallExpression(call) => expr = &call.callee,
      _ => return false,
    }
  }
}
