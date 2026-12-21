#### In-depth

Rolldown uses Oxc under the hood for transformation.

Rolldown lowers standard decorators and auto-accessors when you set a concrete `transform.target` such as `es2026`.
With `esnext` or no target, it preserves this syntax.
Set `transform.decorator.lower` to `true` to always lower it or `false` to preserve it for a later transform.
`transform.decorator.legacy` takes precedence when enabled.

Use the default runtime helpers for decorators. Babel's external helpers do not provide all the helpers Oxc needs.
