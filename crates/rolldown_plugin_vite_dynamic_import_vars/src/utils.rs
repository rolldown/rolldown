use std::path::Path;

use rolldown_utils::pattern_filter::filter as pattern_filter;

use super::ViteDynamicImportVarsPlugin;

impl ViteDynamicImportVarsPlugin {
  pub fn filter(&self, id: &str, cwd: &Path) -> bool {
    if self.include.is_empty() && self.exclude.is_empty() {
      return true;
    }

    let exclude = (!self.exclude.is_empty()).then_some(self.exclude.as_slice());
    let include = (!self.include.is_empty()).then_some(self.include.as_slice());
    pattern_filter(exclude, include, id, &cwd.to_string_lossy()).inner()
  }
}

/// Check if code contains a dynamic import pattern (`import(` or `import.defer(`),
/// allowing whitespace or comments between tokens.
/// This is a fast check to avoid parsing files that don't contain dynamic imports.
pub fn has_dynamic_import(code: &str) -> bool {
  let bytes = code.as_bytes();

  let mut i = 0;
  while i + 6 < bytes.len() {
    // Find "import"
    if let Some(pos) = memchr::memmem::find(&bytes[i..], b"import") {
      let abs_pos = i + pos;

      // Check word boundary before "import"
      if abs_pos > 0 {
        let prev = bytes[abs_pos - 1];
        if prev.is_ascii_alphanumeric() || prev == b'_' || prev == b'$' {
          i = abs_pos + 6;
          continue;
        }
      }

      // Skip whitespace after "import"
      let mut j = abs_pos + 6;
      while j < bytes.len() && bytes[j].is_ascii_whitespace() {
        j += 1;
      }

      if j < bytes.len() {
        // Check for '(' or '/' (slash covers comments between import and '(' / '.')
        if bytes[j] == b'(' || bytes[j] == b'/' {
          return true;
        }
        // Check for `import.defer(` (with optional whitespace/comment after '.')
        if bytes[j] == b'.' {
          let mut k = j + 1;
          while k < bytes.len() && bytes[k].is_ascii_whitespace() {
            k += 1;
          }
          if k < bytes.len() && bytes[k] == b'/' {
            return true;
          }
          if bytes[k..].starts_with(b"defer") {
            let after_defer = k + 5;
            if after_defer < bytes.len()
              && (bytes[after_defer] == b'('
                || bytes[after_defer] == b'/'
                || bytes[after_defer].is_ascii_whitespace())
            {
              return true;
            }
          }
        }
      }

      i = j;
    } else {
      break;
    }
  }
  false
}

#[cfg(test)]
mod tests {
  use super::has_dynamic_import;

  #[test]
  fn detects_dynamic_and_deferred_imports() {
    assert!(has_dynamic_import("import(`./pages/${name}.js`)"));
    assert!(has_dynamic_import("import /* comment */ (`./pages/${name}.js`)"));
    assert!(has_dynamic_import("import.defer(`./pages/${name}.js`)"));
    assert!(has_dynamic_import("import . defer (`./pages/${name}.js`)"));
    assert!(has_dynamic_import("import/* comment */.defer(`./pages/${name}.js`)"));
    assert!(has_dynamic_import("import./* comment */defer(`./pages/${name}.js`)"));
    assert!(has_dynamic_import("import.defer/* comment */(`./pages/${name}.js`)"));
    assert!(has_dynamic_import("import.\n  defer(`./pages/${name}.js`)"));

    assert!(!has_dynamic_import("import foo from './foo.js'"));
    assert!(!has_dynamic_import("import.meta.url"));
    assert!(!has_dynamic_import("import.meta.glob('./pages/*.js')"));
    assert!(!has_dynamic_import("import.deferred(`./pages/${name}.js`)"));
    assert!(!has_dynamic_import("const x = import.defer"));
    assert!(!has_dynamic_import("myimport.defer(`./pages/${name}.js`)"));
    assert!(!has_dynamic_import("$import.defer(`./pages/${name}.js`)"));
  }
}
