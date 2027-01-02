#[derive(Debug, Copy, Clone, PartialEq, Eq)]
/// represent the side-effects of module is derived from `side effect hook`, package.json or analyzed from source file
pub enum DeterminedSideEffects {
  /// Including the side effects from package.json and hook side effects
  UserDefined(bool),
  Analyzed(bool),
  /// Align with rollup moduleSideEffects
  NoTreeshake,
}

impl DeterminedSideEffects {
  /// get the boolean value of the side effects enum
  pub fn has_side_effects(&self) -> bool {
    match self {
      DeterminedSideEffects::UserDefined(v) | DeterminedSideEffects::Analyzed(v) => *v,
      DeterminedSideEffects::NoTreeshake => true,
    }
  }
}

#[derive(Debug, Clone)]
/// A field in `package.json`
pub enum SideEffects {
  Bool(bool),
  String(String),
  Array(Vec<String>),
}

impl SideEffects {
  pub fn from_resolver(value: &oxc_resolver::SideEffects) -> Self {
    match value {
      oxc_resolver::SideEffects::Bool(v) => SideEffects::Bool(*v),
      oxc_resolver::SideEffects::String(v) => SideEffects::String(normalize_pattern(v)),
      oxc_resolver::SideEffects::Array(v) => {
        SideEffects::Array(v.iter().map(|pattern| normalize_pattern(pattern)).collect())
      }
    }
  }
}

fn normalize_pattern(pattern: &str) -> String {
  let trimmed_str = pattern.trim_start_matches("./");
  let mut normalized_glob = if trimmed_str.len() != pattern.len() || !trimmed_str.contains('/') {
    format!("**/{trimmed_str}")
  } else {
    trimmed_str.to_owned()
  };
  // `fast_glob` reads a leading `!` as a negation, but `sideEffects` is a positive allowlist and
  // `!foo.js` is a legal path. Escape it so the pattern keeps matching literally.
  if normalized_glob.starts_with('!') {
    normalized_glob.insert(0, '\\');
  }
  normalized_glob
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HookSideEffects {
  True,
  False,
  NoTreeshake,
}

impl HookSideEffects {
  /// The value `getModuleInfo().moduleSideEffects` shows for this hook value. Tree shaking reads
  /// `true` differently: it still analyzes the statements.
  pub fn declared(self) -> DeterminedSideEffects {
    match self {
      HookSideEffects::True => DeterminedSideEffects::UserDefined(true),
      HookSideEffects::False => DeterminedSideEffects::UserDefined(false),
      HookSideEffects::NoTreeshake => DeterminedSideEffects::NoTreeshake,
    }
  }
}
