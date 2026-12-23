# CSS chunking with `renderBundle`

This experimental plugin uses the module graph to preserve the order of CSS imports for each page. It uses the `renderBundle` hook from this checkout. It requires no changes to the JS chunking algorithm.

## Run the example

After [setting up the repository](../../docs/development-guide/setup-the-project.md), run these commands from the repository root.

```sh
just build-rolldown
cd examples/css-chunking
pnpm test
pnpm build
python3 -m http.server 8080 --bind 127.0.0.1
```

Open [Sale](http://127.0.0.1:8080/?page=sale) and [Sign up](http://127.0.0.1:8080/?page=signup). The first button changes from green to purple. The disabled button stays gray. Each page lists the stylesheets in document order.

## Why the shared styles need two files

Both pages import the same three shared stylesheets. The page color sits between them.

```text
Sale      base → text → sale   → disabled
Sign up   base → text → signup → disabled
```

Putting all three shared styles in one file leaves no place to insert the page color between `text` and `disabled`. If the page color comes last, it overrides the disabled color. If it comes first, the base color overrides it. All three selectors have the same specificity.

The [plugin](./css-chunking-plugin.js) keeps the CSS text in module metadata during `transform`. In `renderBundle` it walks the static imports of each entry and dynamic entry in source order, visiting each module once per entry. It joins two styles only when every occurrence of the first is immediately followed by the second and every occurrence of the second is immediately preceded by the first.

```text
Sale      [base + text] → [sale]   → [disabled]
Sign up   [base + text] → [signup] → [disabled]
```

Each bracket is one asset. Replacing a run by a link preserves its position in every list. The two-way check also prevents an entry from receiving extra styles. For example, if a third page uses only `text`, the plugin must split `base` and `text`. This can produce small files. The plugin prioritizes sharing and order over a request budget.

The plugin prepends a loader to the rendered entry before hashing. It appends the links in order, then waits for them in parallel before running the entry body. Static JS dependencies can execute earlier.

## Scope

This example loads one route per fresh document. It assumes browser ESM, top-level await, separate route chunks with entry facades, and side-effect imports of self-contained CSS. It walks the static module graph before accounting for tree shaking. It does not implement CSS Modules, CSS `@import` processing, URL rebasing, or stylesheet removal on client-side navigation.
