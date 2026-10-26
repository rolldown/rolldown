use oxc_str::CompactStr;

/// One property that code reads from the result of a `require()` call, e.g. `foo` in
/// `require('./lib.js').foo` or in `const { foo } = require('./lib.js')`.
///
/// A `require()` call has a list of these only when every read of its result names a property;
/// any other read keeps all exports of the required module. See
/// internal-docs/commonjs-require-tracking/implementation.md.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RequireNamedRead {
  pub name: CompactStr,
  /// The read is the callee of a call, e.g. `lib.foo()`. Such a call passes the whole exports
  /// object as `this`, so the called function can read any export through it.
  pub called: bool,
}
