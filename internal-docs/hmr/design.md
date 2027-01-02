# Client-Side HMR — Design & Principles (Full Bundle Mode)

> **Implementation map** — the server-side step order lives in
> [dev-engine/implementation.md](../dev-engine/implementation.md)
> ("Inside `compute_hmr_update_for_file_changes`" and "Inside
> `render_patch`"); the lazy path in
> [lazy-compilation/implementation.md](../lazy-compilation/implementation.md).

## Summary

In Full Bundle Mode (FBM, `bundledDev` in Vite code), HMR decisions
happen in the browser, and the browser also asks for the code it needs.

On a file change the server rebuilds the changed modules and pushes one
message to every tab. The message has ids only, no code:

- `changedIds` — the modules that changed (the seed of the client walk)
- `staleIds` — every module whose factory the rebuild made outdated
- `gen` — the number of this rebuild
- `seq` — a per-connection counter that Vite adds

The client walks its own graph and finds the **update set** `U`: the
modules that run again. If it lacks code to run `U`, it makes one GET for
a patch. The query of that GET describes the client: which engine it
talks to, the newest rebuild it knows, `U`, the modules it executed, and
the factories it holds of modules it did not execute. The server answers
from that request alone. It keeps no record of any tab.

Two client stores make this possible:

- the **module factory map**: re-runnable module code (`registerFactory`)
- the **module graph**: rows sent as compiler data (`registerGraph`,
  `crates/rolldown/src/hmr/module_graph_delta.rs`)

The server keeps one engine-wide record, the **HMR session**
(`HmrSession`, `crates/rolldown_common/src/hmr/hmr_session.rs`): the
epoch, the generation, a stamp per module, a number per module, and the
last 64 updates.

Terms used below:

- A **payload** is the code a pull gets: for an update, for a lazy
  `import()`, or for a `loadDynamic`. The entry chunk is not a payload.
- A **client** is one browser tab.
- A **stamp** is the number of the rebuild that last changed a module's
  rendered factory. A module that never changed has stamp 0.
- The **generation** (`gen`) is the number of the newest rebuild that
  stamped any module.

The runtime store is exported as `rolldown/experimental/runtime`; the
Vite client subclasses it and installs the HMR hooks
(`packages/vite/src/client/bundledDevClient.ts`). The HMR judgment
itself lives in Vite's `BundledDevHMRClient`
(`packages/vite/src/shared/bundledDevHmr.ts`).

This document records the reasons: why the boundary is computed on the
client, and why the client describes itself in the request instead of
the server keeping a record of it.

## The core split: each side owns only what it can observe

- The **client owns its state**: the module cache (= the executed set),
  the factory map, and acceptance (`hot.accept` registrations). Only the
  client knows these exactly, and only at the moment it reads them.
- The **server owns sources and history**: the module graph, the module
  code, the stamps, the generation, the module numbers, and the recent
  updates. It holds nothing about any single client.
- **The client describes itself only when it needs code.** It sends its
  state as part of the pull it makes anyway. The
  protocol has no hello session, no delivery ack, and no state report
  ahead of time.

The messages are:

| Direction       | Message                     | Carries                                                  |
| --------------- | --------------------------- | -------------------------------------------------------- |
| server → all    | push (`bundled-dev-update`) | `changedIds`, `staleIds`, `gen`, `seq`                   |
| client → server | pull GET                    | epoch, known gen, `U`, lazy targets, executed, factories |
| client → server | payload map GET (devtools)  | the id of a sourcemap Vite served a link to              |
| client → server | have-set POST (long query)  | the query of the next pull                               |
| client → server | reload request              | the reason                                               |

Updates, lazy loads and `loadDynamic` all use the one pull route.

Every principle below follows from this split.

## Design principles

### 1. Boundary computation runs on the client

Whether a module has **executed** decides where the boundary is: an
importer that never ran cannot accept anything. Only the browser knows
this exactly. Rejected: keep the computation on the server and have
clients report which modules ran. Reports have no barrier — at change
time the server only knows what has already arrived. Example: a tab
opens a route and `settings.js` runs. The user saves `settings.js`
before the tab's report reaches the server. The server thinks the module
never ran and computes a wrong update. No protocol change removes this
timing gap.

On the client the check is a module cache lookup (`isExecuted`). Every
payload kind enters a module into the module cache before the module's
own statements run, so the module cache _is_ the executed set — exact,
per client, nothing to wait for. Multiple tabs need no extra work.

The same rule covers `import.meta.hot.invalidate()`. No rebuild
happened, so there is no push. The client walks from the caller's
executed importers on its own, runs `ensureRunnable` (principle 5) on
the result, and applies it (`applyInvalidate`). The walk remembers
which module called `invalidate()` (`firstInvalidatedBy`); an update
that comes back to that module is a full reload, not a loop.

### 2. The client describes itself in the request, at the moment of need

The server needs to know what a client lacks before it can render code
for it. The client tells it, inside the GET it makes to load that code:

```
/__rolldown_hmr_patch.js?s=<epoch>&g=<knownGen>&u=<U>&l=<L>&e=<E>&f=<F>&n=<nonce>
```

- `u` — the update set `U`, a `loadDynamic` target, and the dropped
  factories of `droppedDeps` (principle 4)
- `l` — the targets of lazy `import()` calls (`requestLazy`). The server
  compiles a route that is not in the graph yet, then answers like any
  pull. It reads only numbers it gave out, and it looks them up in the
  graph, so a request never makes it resolve a path
  ([lazy-compilation/design.md](../lazy-compilation/design.md))
- `e` — the executed modules (module cache keys) minus `U`
- `f` — the modules whose factory the client holds and that are not in
  `e`. A module in `e` keeps its exports, so the server never reads its
  factory. In lazy mode almost every factory belongs to a module that ran,
  so `f` is short.
- `n` — a nonce, so each URL is new (the browser keeps one module record
  per URL). The payload passes it back to `beginPayload`, so the runtime
  knows which of its pulls the payload answers. Every runtime in the realm
  takes it from one counter: Vite's module runner makes a new runtime on a
  full reload, and code from before the reload can still pull through the
  old one, so per-runtime counters would give two pulls the same URL

An empty set is left out. So is `g` while the client does not know it
(principle 3). A query longer than 6000 characters goes to the server in
a POST body first, and the GET carries only a token for it (principle 6,
"Request size").

The client builds this query right before the GET, after `markStale`
(principle 4). So it is exact at the moment the server reads it. Nothing
can land between "the client reported" and "the server rendered", because
the report and the request are the same message. The POST path is the one
exception: the report is the POST and the request is the GET after it.
A push can land in between. `ensureRunnable` (patch) and `requestLazy`
(lazy load) check again after the payload and make a second request if
needed (principle 5 and principle 6, "Request size").

The server reads the request with `holds_current` and
`collect_unheld_sync_deps` (principle 7) and carries exactly the code
the client cannot run without.

The cost is the same as a server that keeps a record and pushes code:
one push and one GET per update. A client whose walk finds nothing to do
makes no GET at all.

Rejected: **a server-side record per tab** of which factories landed
there, written from a delivery ack that each payload sends back. Its
problems:

- The record is always behind the client. It needs acks, a pending
  list for payloads that were rendered but not yet acked, and rules for
  a payload that throws before its ack.
- The server does not know `U` at push time. It must predict `U` with
  its own importer walk on static accept data, and render one patch per
  tab before the push goes out. A wrong prediction costs bytes (too
  much) or a reload (too little).
- A new tab has no record. The server must guess what the entry chunk
  ran from the static output, and the guess is wrong when the tab loaded
  an older output than the latest build.

Rejected: **render the patch for every tab at push time**. It needs the
per-tab record above, and it renders code that a tab whose walk is a
no-op never fetches.

### 3. The module graph ships as compiler data

The client walk needs the import graph. Webpack learns it by
intercepting every `require`; FBM cannot — the bundle stays
**scope-hoisted** (all modules share one function scope, as in prod, so
there is no per-module wrapper call to hook). Instead, every payload
has one `registerGraph(delta)` statement with one graph row per module
in the payload: its static and dynamic `import()` edges, in separate
sets, unioned by `getImporters`. The client merges deltas into one flat
graph; the newest row for a module replaces the older one. A common
chunk inlined by `inlineChunks` registers its
modules' rows from its factory (see
[inline-common-chunks/design.md](../inline-common-chunks/design.md#dev-mode)).

Each row set also carries what the request needs (principle 6):

- `nums[i]` — the session number of `ids[i]`, for every id: rows and
  foreign edge targets. So the client can name an `import()` target it
  has no row of yet (principle 5)
- `epoch` — the engine's epoch, on full-build rows only. A payload's
  request already proved the epoch.

A payload's rows get the payload's generation from its first statement,
`beginPayload(G)` (principle 7). Full-build rows carry no generation, so
the full-build output does not change when only the generation moved.
Example: an edit and its undo give an entry chunk that is byte for byte
the first one, and the browser reuses the code it compiled for it (V8
keeps compiled code per script content). With `gen` in the rows, the
undo would change one number in a 5 MB bundle, and the page would
compile all of it again. The engine gives the generation with the output
instead (`BundleOutput::hmr_generation`, the second argument of the dev
engine's `onOutput`). The server tells it to the client that
loads this output, and the client calls `runtime.setOutputGeneration(gen)`
before the first push:

- **Browser.** Vite puts it in the HTML it serves, as
  `<meta name="vite-bundled-dev-generation" content="N">`
  (`indexHtml.ts`, from `BundledDev#outputGeneration`), and the Vite
  client reads it at boot (`bundledDevClient.ts`). The HTML etag comes
  from the HTML with the tag. The page fetches the HTML before the
  chunks, and the output only moves forward, so the generation in the
  HTML is never newer than the code the page runs. An older one only
  costs a catch-up. A meta tag, not an inline script, so a page with a
  CSP needs no nonce for it.
- **Module runner.** `fetchModule` returns the generation with each
  output chunk (`rolldownGeneration`). The first chunk the runner fetches
  is the entry, and the runner calls `setOutputGeneration` with it. Until
  then the runner's generation is unknown, and a push only marks modules
  stale. The entry can be older than such a push. So when the entry ran
  and `missedUpdate()` holds, `ModuleRunner#import` pulls the catch-up
  and applies it before it returns (principle 4).
- **No generation.** A client that cannot learn the generation of its
  output has `knownGen = -1`, and its requests leave out `g`. Two clients
  do this: a Vite page whose HTML Vite did not serve (backend
  integration), and the default client of `dev()`
  (`runtime-extra-dev-default.js`). The dev engine reads such a request
  as of the generation of its last successful output
  (`DevContext::output_generation`, filled in by `ClientHave::parse_query`),
  which is most likely the output the page loaded. A `g` in the request
  always wins, and Vite adds the same value itself before the engine sees
  the request. Before the first successful build there is no such value,
  and the request gets Reload; the epoch check still runs first. The
  client takes the generation from the answer's `beginPayload(G)`. After a
  push the client pulls once even when it can run the update, so it
  learns the generation early. Limit: if the page missed updates and the
  output was built again before its first request, the request names a
  newer output than the one the page runs, and the changes in between are
  not caught up. Updates are missed when they are pushed after the page
  loaded and before it connected. The default client also misses them
  while its socket is closed (see principle 8).

Example: the page loads the output of gen 3, and its HTML says 3. The
user saves `a.js` before the page connects. The push of gen 4 does not
reach it. Then the user saves `b.js`, and the page gets the push of gen 5.
It is not 3 + 1, so the page asks with `g=3`, and the catch-up brings the
change of `a.js`.

A row also says whether its module is an entry (`isEntry`). The page
started each entry, and only a page load starts it again. So when an
update removes an entry from the module cache and no boundary runs it
again, the client reloads. A module that is not an entry and has no
importer that ran is no longer imported, so the update stops there.
Webpack records a similar fact at run time (`module.hot._main`: no
parent's `require` ran the module first). FBM has no `require` call to
watch, so the compiler sends the flag.

Rejected: an edges argument on `registerModule` (the call that enters a
module into the module cache). A module registers itself only when it
runs, so those edges would exist only for modules that ran — but the
walk needs the full static graph. When the walk reaches a module whose
importers never ran, it must know whether importers exist at all: "no
importers" and "importers exist but none ran" are the same reload
reason, but the check needs the edges to say so. Per-module edges also
cost more bytes: each row would repeat its importer ids as strings,
while the delta interns each id once.

### 4. `markStale` keeps held factories current

A push lists `staleIds`: every module the rebuild stamped. That is the
changed modules, the modules the rebuild added, and the importers whose
factory changed because an importee's interop facts changed (principle
7). `changedIds` is only the walk seed and is often smaller.

On every push the client runs `runtime.markStale(staleIds, gen)`, also
when its walk finds nothing to do. For each id whose factory value
(`factoryGens`: the larger of the generation of the installed factory and
the floor) is below `gen`, it deletes the factory and sets the value to
`gen`.

It raises `knownGen` to `gen` only when `gen` is `knownGen + 1`.
Generations are consecutive: each `Changed` update and each engine full
reload adds exactly 1 (`begin_rebuild`, `begin_full_reload`). So a push
that skips a generation means the client missed an update: it was pushed
before the client connected, or it was an engine full reload, which
sends no push. Only the server knows what a missed update changed. So
`knownGen` stays, `pushedGen` records the push, and `ensureRunnable`
pulls while `pushedGen > knownGen`, also when the update can run. The
answer is a catch-up (principle 6), or Reload when the missed update
was an engine full reload or is no longer kept. A client that ran no
module yet does not pull: it has nothing to catch up.

A push that lands before the page ran its output does not raise
`knownGen` either. The Vite client script runs before the chunk scripts,
so the WebSocket can deliver a push while a large entry chunk still
loads. That entry then runs the code from before the push. So the
runtime raises `knownGen` only after full-build rows registered
(`epoch` is set). Until then the push counts as missed. Module scripts
run before `DOMContentLoaded`, so on that event the Vite client calls
`catchUpMissedUpdates`: when `missedUpdate()` holds, it pulls the
catch-up and applies it, as for any missed update. The module runner
does the same in `ModuleRunner#import`, after its entry ran and before
`import()` returns.

Example: the HTML says gen 3. The user saves `a.js`, and the push of
gen 4 lands while the entry chunk downloads. `knownGen` stays 3. The
entry runs the old `a.js`. On `DOMContentLoaded` the client asks with
`g=3`, and the catch-up brings the change of `a.js`.

This gives two rules:

- **Every held factory is current as of `knownGen`.** So `f` in the
  request means "current copies", and the server can check it with one
  comparison: `holds_current(m) = f.has(num(m)) && latest[m] <= g`. A
  skipped generation does not raise `knownGen`, so this rule holds after
  a missed update too.
- **The push's `gen` is a floor.** `registerFactory` drops a copy from a
  payload rendered at an older generation. A payload rendered before the
  update, landing after the push, cannot install an old factory.

Example: the tab holds a factory of `baz.js` from a payload of gen 1. A
push says `staleIds: ["baz.js"], gen: 2`. The runtime deletes the factory
and sets the floor to 2. A lazy payload that the server rendered just
before the rebuild lands next, at gen 1. `1 < 2`, so its `baz.js` is
dropped. The next request sends `f` without `baz.js`, and the server
carries the new copy.

That works when the next request walks to `baz.js`. A dropped factory of
a module that did not run, but that a module which ran reaches through
static imports, is different: a `require()` inside a function of `a.js`
runs `b.js` later, and synchronously. No walk reaches `b.js`, because
`a.js` keeps its exports. So `markStaleAt` records such a module in
`droppedDeps`, and the next pull names it as a root in `u`. When the
update needs no pull, the Vite client calls `runtime.refetchDropped()`
after the update, in the background: one pull at a time. A module is
recorded when `markStale` moves its floor. An earlier drop that a pull
still carries is not lost: it goes back when the pull settles.

The path from the module that ran passes only modules that did not run
and hold a factory (`hasExecutedAncestor`), because only a factory calls
`initModule` on its deps. Example: `a.js` ran and requires `b.js` inside
a function, and `b.js` imports `c.js`. The client holds the factories of
`b.js` and `c.js`, and ran neither. A push drops `c.js`. The `require()`
runs the factory of `b.js`, which runs `c.js`, so `c.js` is recorded. If
`b.js` holds no factory, the path ends there: `b.js` can run only after
a pull brings its factory, and that pull also carries its unheld static
deps, `c.js` included.

One case needs a second check. A refetch pull for `b.js` leaves while
the client still holds `c.js`, so the server does not carry `c.js`. A
push drops `c.js` while the pull is on the way. At that moment `b.js`
holds no factory, so `c.js` is not recorded. So when a pull settles, the
client walks the static deps of each dropped module it took, through
modules that did not run and hold a factory, and records each dep that
lost its factory (`recordDroppedDepsBelow`).

A pull takes the ids out of `droppedDeps`. When it settles, with a
payload, a Reload body or a failure, each taken id that still has no
factory, did not run, and is still reached that way goes back. A refetch
runs a second time when ids were added while its pull ran: by a push, or
by the check above. It also runs a second time when its pull put ids
back and its payload was newer than the payload before it. Example: a
refetch payload rendered at gen 3
lands after the push of gen 4 for the same module, so its copy is
dropped; the second run gets the gen-4 copy. If a pull fails, the
`require()` later finds no factory, and the page reloads (Failure
policy).

#### Wrapped modules that did not run

A full-build chunk keeps a CommonJS module in a wrapper, and also an ES
module that is required, or imported by a wrapped module.
`require_x()` or `init_x()` runs the body on the first call. That call
can come after the file was edited, so the body in the chunk can be
older than the code on the server. In dev mode the runtime makes these
wrappers:

```js
var require_dep = __rolldown_runtime__.wrapCommonJs("dep.cjs", (exports, module) => { … });
var init_util = __rolldown_runtime__.wrapEsm("util.js", (ns) => ns ? util_exports = ns : util_exports, () => { … });
```

The runtime class and the generated code must come from the same
Rolldown version. Vite loads the class from the installed `rolldown`
package, so they always match there.

Until the module runs, its body is a factory that the runtime holds at
generation 0 (`builtFactoryIds`). It works like any other factory:

- A push drops it (`markStale`), so a body that is older than the
  client knows never runs.
- It is in `f`, so a pull does not carry the module. A pulled factory
  runs the body through `initModule`.
- `hasExecutedAncestor` passes through it. So a dropped module that a
  wrapper requires, while a module that ran reaches the wrapper, goes
  to `droppedDeps`, and the client pulls it again. For a module whose
  code is in a loaded chunk, the walk also follows `import()` edges: a
  chunk inlines the `import()` of its own modules
  (`Promise.resolve().then(() => (init_x(), x_exports))`).

The first call of the wrapper runs the newest code that the client
holds: the body, or the factory that a pull brought. When the client
holds neither, `initModule` throws `MissingFactoryError`, and the page
reloads (Failure policy) instead of running old code. After the module
ran, the body is no longer a factory. A wrapper runs only once, so an
update runs the module again from a pulled factory.

```mermaid
flowchart LR
  E["edit dep.cjs"] --> P["push: staleIds [dep.cjs]"]
  P --> D["markStale drops the body of dep.cjs"]
  D --> R["refetchDropped pulls dep.cjs"]
  R --> C["first require_dep()"]
  C --> F["the pulled factory runs: new code"]
  D -. "the pull is not done yet" .-> M["MissingFactoryError: reload"]
```

Example: `main.js` ran, and calls `require('./mid.cjs')` inside a
function. `mid.cjs` requires `dep.cjs`. Neither ran. The user edits
`dep.cjs`, and the push drops its body. `main.js` reaches `dep.cjs`
through `mid.cjs`, which holds its body, so the client pulls `dep.cjs`.
Later `require_mid()` runs the body of `mid.cjs`, and its
`require_dep()` runs the pulled factory of `dep.cjs`. The edit itself
does not reload the page.

An ES wrapper needs more rules. Its importers in the chunk read its
bindings directly (`value`, not `util_exports.value`). When a pulled
factory runs the module, these bindings stay empty, and only the
namespace variable gets the exports (the second argument of `wrapEsm`).

- When the body of an ES wrapper is dropped, the bodies of its ES
  importers that did not run are dropped too (`dropFactory`), and the
  client pulls them. A CommonJS importer reads `require_x()` or the
  namespace variable, so it keeps its body.
- Chunk code can still run some importers that did not run, whatever
  the client holds for them: a wrapper that keeps its helper (an async
  body), a plain module of a chunk that runs right now, and a runtime
  wrapper whose chunk installed its body after the push. Before a
  pulled factory runs the module, `wrapEsm` checks for such an importer
  (`hasBindingReader`, over the modules of the loaded chunks,
  `chunkCodeIds`). If there is one, it throws `MissingFactoryError`, so
  the page reloads instead of giving that importer empty bindings.
- In an import cycle, a pulled factory of a dep can ask for the module
  through `initModule` while its body still runs, before the body
  registered it. The body then registers its namespace variable right
  away, which the chunk already holds.

Rejected: a check at the top of the body that runs a held factory
instead (`if (hasFactory(id)) …`). It runs old code when the client
holds no newer factory, it does not make the client pull the deps of a
module that did not run, and it cannot reach the bindings that ES
importers read.

Limits:

- Some wrappers keep their helper, so their first run still runs the
  code of the chunk: an async body (top-level `await`), a CommonJS
  wrapper with a second argument (`import defer`), a hoisted
  `function init_x()` wrapper (execution order, cycles), and the
  `__esmState` wrappers of `import defer`. When such a wrapper imports
  an ES wrapper whose body was dropped, the page reloads (see above).
- A push can arrive while the page still loads its chunks. It can drop
  a module before the chunk of that module runs. The chunk then cannot
  install the body, so the first run of the module reloads the page.
  The same happens to a chunk of a newer output, which Vite's module
  runner can load: its body is current, but the floor of the push
  refuses it.
- A module that ran from its body and was then updated runs again from
  a pulled factory. An importer in the chunk that did not run yet still
  reads the values of the first run.

A push at or below `appliedGen` (the newest generation the client
already applied) only runs `markStale`. The client does not walk again.

### 5. `ensureRunnable` fetches before anything is removed

Every factory calls `initModule` on each static dep before its body, and
`initModule` is synchronous. So the whole static closure of what will
run must be in place before the update removes anything from the module
cache. `runtime.ensureRunnable(U)` makes sure of that:

1. `canRun(U)` follows static rows from every module in `U`. Members of
   `U` count as not executed, because the update removes them. A module
   that executed and is not in `U` stops the walk: its exports stay
   live. Any other module it reaches needs a row and a factory.
2. If `canRun(U)` is true, the update applies.
3. Otherwise the client imports `patchUrl(U)` (principle 2) and checks
   again. After two pulls it gives up and asks for a full reload.

A second pull is needed only when the client changed while the first
payload was on the way, for example a newer push marked a carried
module stale. The second request describes the client as it is then.

**Plain `import()` in a factory.** A factory compiles a plain (not lazy)
`import()` to `__rolldown_runtime__.loadDynamic(id)`. The target is not a
static dep, so neither `canRun` nor `collect_unheld_sync_deps` follows
it, and the payload that carried the importer did not carry it. The
client may have never run it nor received its factory: it is new, or it
sits in a full-build chunk the page never loaded. `loadDynamic` runs the
target when `isRunnableHere(id)` holds and `missedUpdate()` is false. A
client that missed an update must not run a factory it holds before the
catch-up, so it pulls first; `requestLazy` has the same rule. Otherwise
it pulls with the target as the update root (`u`). It did not execute, so
it is not in `e`, and the server carries it and its unheld static deps
like any root. Then it checks again, with the same two-pull limit, and
runs the target. Example: an edit adds `import('./route.js')` to a
self-accepting module, and `route.js` is in a chunk the page never
loaded. The patch carries the module only. When the `import()` runs,
the client pulls `route.js` and its static deps that it never ran. A
CommonJS target keeps its interop at the call site:
`loadDynamic(id).then(() => __toESM(loadExports(id)[, 1]))`. The
full build is scope-hoisted and keeps its own `import()` code.

**Plain `import()` of a full-build chunk.** With `devMode.lazy: false`,
the full build keeps a native `import()` of a chunk, and the chunk holds
the code of the output the page loaded. A module in it can be older than
the code on the server. So in dev mode the full build calls the runtime:

```js
__rolldown_runtime__.importChunk('page.js', () => import('./page-B1x9.js'));
```

While the client knows of no update after its output (`outputGen`),
`importChunk` loads the chunk. After that, it pulls the target with its
static deps that did not run, as `loadDynamic` does. The thunk is the
whole rewritten `import()`, also when the target is read from the
exports of a merged or common chunk (`.then((n) => n.x)`). So the
result has the same shape: the namespace of the target, and for a
CommonJS module its `__toESM` view, with the importer's node mode as the
third argument, as in `requestLazy`. A module that a pulled factory already ran through
`loadDynamic` is not run a second time either: the full build's own
`import()` of it also goes through `importChunk`, which returns the same
module.

Example: the page loaded output gen 3. The user edits `leaf.js`, which
only `page.js` imports, and `page.js` sits in a chunk that the page
never loaded. The push of gen 4 changes nothing on the page. When
`import('./page.js')` runs, `importChunk` pulls `page.js` and `leaf.js`,
and the page runs the new `leaf.js`.

Rejected: rebuilding the output before the server answers a chunk
request. The page still runs its old entry chunk and asks for the old
chunk URLs. A chunk of a newer build imports export names of the old
chunks that can differ (a link error, or a silent wrong binding), and
it can import shared chunks under new names, so their modules run a
second time.

Limits:

- An `import()` that started before a push, and whose chunk runs after
  it, runs the old code of its chunk (see "Output that is only partly
  run"). When such a chunk imports an ES wrapper whose body the push
  dropped, the page reloads instead (`hasBindingReader`). An `import()`
  after the push waits for such loads (`chunkLoads`), so the modules of
  their chunks, shared deps included, run once.
- After the first update, an `import()` gives the runtime's namespace
  object of the module, not the native one of the chunk. It is not
  `===` to the result of an `import()` from before the update, and its
  keys are in source order, not sorted.
- After the first update, every `import()` of a chunk is a pull, like
  the load of a lazy route.

If a payload brought a catch-up (principle 6), `ensureRunnable` returns
`caught-up` with the extra changed ids. The Vite client walks again with
them added and calls `ensureRunnable` once more. A second `caught-up`
that adds ids is a full reload. One that adds none is walked again but
not counted: a pull that left before the push can bring the push's own
changes again. After apply, the client sets `appliedGen` to the
`knownGen` it had when `ensureRunnable` returned `ready`. For
`import.meta.hot.invalidate()`, the caught-up ids are walked without
`firstInvalidatedBy`: a new edit of the module that invalidated is a
normal update, not an update that propagated back to it.

A catch-up can also come with a pull outside an update: a lazy load, a
`loadDynamic` pull, or a refetch. Then no walk is waiting for
it. So once the request settled (the requested module ran, or the
request failed after the catch-up landed), the runtime calls
`hooks.onCaughtUp()`, and the Vite client queues an update with the
caught-up ids (`catchUpMissedUpdates`). The new module ran against the
old code of those modules for that short time, as a module that runs
right before a push does.

Limit: a push that arrives after such a request, for a module that the
request ran for the first time, walks from that module although it
already runs the pushed code. The module runs a second time, or the page
reloads when no boundary accepts it. When the push was lost instead, the
catch-up does not list the module (see "Catch-up").

Lazy loads and `loadDynamic` are not queued behind the update. A module
can run while the client waits for a pull or for a `vite:beforeUpdate`
listener, and it binds the exports of the modules it imports at that
moment. If it imports a module of the update, it must be in the update
too. A catch-up that lands in the same wait can also drop a factory of
the update. So the runtime counts `registerModule` calls:

- after `ready`, a changed count makes the client walk again;
- right before the client removes the update from the module cache, in
  the same synchronous step, it checks the count and `canRun(U)` once
  more. If the count changed or `canRun(U)` is false, it prepares the
  update again (at most three times, then a full reload).

### 6. Numbers, epoch and generation make the request small and safe

- **Module numbers.** Every module gets a number on first sight. Numbers
  are append-only for the whole engine life: a full build, a cache clear
  or a lazy scan never reuses or moves one. A lazy proxy target gets its
  number under the target's own id before its first visit, so
  `requestLazy` can name it. Rows carry them, and the
  client sends sets of modules as sets of numbers. A module with no
  number is left out; the server then counts it as not executed and not
  held, which can only add bytes.
- **Set encoding.** Each set has two forms. The client sends the shorter
  one, after a one-character prefix. On equal length it picks `b`.
  - `b` — a bitset: bit `i` is set for number `i`, bytes in
    little-endian bit order, base64url without padding. Example:
    `{0, 3, 8, 17}` is the bytes `09 01 02`, sent as `bCQEC`.
  - `d` — the sorted numbers as LEB128 varints of their gaps, base64url
    without padding. The first varint is the first number, and each next
    one is the number minus the one before it. Example: `{5, 1000, 10000}`
    has the gaps `5, 995, 9000`, the bytes `05 e3 07 a8 46`, sent as
    `dBeMHqEY`. Its bitset would be 1251 bytes.

  A bitset costs about `n / 6` characters, where `n` is the highest
  number in the set. Numbers are never reused, so `n` grows with every
  module the engine has seen, also modules this tab never loaded. A gap
  list costs about 4/3 characters per member when the members are close
  together (a gap below 128 is one byte). Numbers are given out per build
  and per payload, so the modules of one route get close numbers. So
  a tab that ran a few routes of a large app sends short gap lists, and a
  tab that ran most of the app sends bitsets.

- **Decoding limits.** The server parses the sets in
  `crates/rolldown_common/src/hmr/client_have.rs`, with the session's
  number count. It rejects a set with another prefix, a set that names a
  number at or above that count, a varint that is cut off, longer than
  needed, or too large for a `u32`, a gap of 0, and input longer than any
  valid set of the session. The decoded set is a bitset of at most
  `count / 8` bytes, whatever the input. A rejected query is a Reload
  ("the query does not parse" below).
- **Epoch.** Each `DevEngine` picks a random nonzero `u32`. A tab that
  survived a dev server restart has numbers that mean other modules in
  the new engine. Its epoch does not match, so it reloads.
- **Generation.** A new page starts with `knownGen` equal to the
  generation of the output it loaded (`setOutputGeneration`, principle
  3). A push raises it by one, and a catch-up to the server's
  generation (principle 4).

**Catch-up.** A request can reach the server after a rebuild that the
client has not heard of yet (its push is still on the way). The payload
is rendered from the current graph, so its factories may expect the
newer modules. The session keeps the last 64 `Changed` updates (ids
only). When `g` is older than the session's generation, the payload
has one statement right after its prelude:

```js
__rolldown_payload__.catchUp([
  { gen: 4, changedIds: ['b.js'], staleIds: ['b.js'] },
  { gen: 5, changedIds: ['a.js'], staleIds: ['a.js', 'x.js'] },
]);
```

It lists the kept updates with a generation in `(g, G]`, oldest first,
and each entry acts like the push the client missed: the runtime marks
its stale ids stale at the entry's `gen`. Each id is listed only under
the newest entry that names it, so its floor is its current stamp. An
entry with no ids left is left out, and so is an empty `changedIds`. The
changed ids of entries newer than `appliedGen` go to the caller of
`ensureRunnable` (principle 5), but only of modules that are in the
module cache when the catch-up runs. Any other module has not run yet,
and it runs the code of this payload or newer. The runtime keeps each such id with the
generation of its entry, and drops it once `appliedGen` reaches that
generation. Example: the update of gen 2 is `ready`, and the client
waits for a `vite:beforeUpdate` listener. A lazy payload asked for at
`g=1` lands then, with the change of `a.js` at gen 2. The update of gen
2 runs `a.js` and sets `appliedGen` to 2, so `a.js` is not walked a
second time.

One `gen` per entry, not one for the whole catch-up: two requests from
the same old `g` can be rendered on both sides of a rebuild. With one
catch-up gen, the newer payload's catch-up would drop a current factory
that the other payload installed.

The server answers **Reload** instead of a payload when:

- the epoch does not match
- `g` is newer than the session's generation
- an update after `g` is no longer kept (the session keeps 64), or `g`
  is older than the last engine full reload (Failure policy). Both set
  one floor, `min_client_gen`: a `g` below it reloads.
- the query does not parse, or its token is unknown or expired (Vite
  answers this one itself; see "Request size")
- no build has a module graph
- for a pull with no lazy routes only: an earlier update was lost
  (Failure policy)

Reload must always end in a page reload. A failed import cannot say
that: for a lazy or plain `import()` it only rejects the user's
promise, the same as a compile error (HTTP 500). So Vite serves a
Reload with status 200 and this body:

```js
__rolldown_runtime__.reloadNeeded('the epoch does not match');
export {};
```

`reloadNeeded` calls `hooks.onReloadNeeded(reason)` once. The Vite
hook requests a reload (Failure policy), and the default client of
`dev()` calls `location.reload()` unless it just reloaded for the same
reason (principle 8). After that, the runtime sends no more
requests: `ensureRunnable` returns `reload`, and a `requestLazy` or
`loadDynamic` call rejects.

**Request size.** Node's default `maxHeaderSize` is 16 KiB for the
request line and all headers, and Vite keeps it. A longer request fails
with 431. So when the query is longer than `maxQueryLength` (6000
characters), `requestQuery` in the runtime sends it first:

1. `POST <haveUrl()>` with the query as the body
   (`application/x-rolldown-hmr-have`). The default URL is
   `/__rolldown_hmr_have`; Vite serves `<base>__rolldown_hmr_have`.
2. The server stores the query and answers a random token as text.
3. The GET carries only the token:
   `__rolldown_hmr_patch.js?t=<token>&n=<nonce>`.

The server resolves the token to the stored query before it calls the
engine, so the engine never sees a token. A body with no `g` gets the
same fill as a query with no `g` ("No generation"), because the engine
fills it in only after the token is resolved. Each token is used once and
expires after 10 minutes. An unknown or expired token gets the same
Reload body as any other Reload. A failed POST rejects like a failed GET.

The store never drops a token before it expires. A GET starts only after
its POST answered, so many lazy loads that start at once send all their
POSTs first. Their GETs then wait in the browser queue (6 connections
per host on HTTP/1.1), and pulls run one at a time. So a GET can
reach the server many seconds after its POST. To bound its memory, the
store refuses new queries instead:

- at most 1024 queries and 64 MiB in all; a POST beyond that gets 503
- a body over 1 MiB gets 413 (about 2 million numbers, far more than a
  real app has)

Vite's client resolves `haveUrl()` against its own module URL, the same
way `import()` resolves the patch URL. With `server.origin` (backend
integration), the page is on another origin, and the POST still goes to
Vite. The default `haveUrl()` is path-absolute, and `fetch` resolves it
against the page. So any other server whose page and scripts can come
from different origins needs the same override.

The POST keeps data on the server, so other sites must not reach it.
The body type is not CORS-safelisted, and a plain form or a `no-cors`
fetch cannot send it. So a page on another origin can only post after a
preflight, and Vite's `server.cors` answers the preflight, the same way
it allows the module scripts. The route compares only the media type, so
a parameter such as `charset` does not matter. Any other body type gets 415.

In middleware mode, a body parser of the parent app can read the body
before Vite sees it. The route then takes the body from `req.body`, and
the 1 MiB limit applies to that body too.

The query is built before the POST, so it describes the client one round
trip before the GET. A push that lands in between is the same case as a
push that lands while a GET is on the way. `ensureRunnable` (patch) and
`requestLazy` (lazy load) check again after the payload and make a second
request if needed (principle 5).

Rejected: **a POST for every request**. It adds a round trip to every
pull, and most queries are short (below). Rejected: **the payload as the
POST answer**. The payload must run as a module of the page, and
`import()` can only make a GET. The module runner has no header limit,
so it never posts (`maxQueryLength = Infinity`).

Query length on generated benchmark apps with 1000, 5000 and 10000 React
components (lazy routes at depth 2 or 3, numbers in lazy mode):

| app   | numbers | tab                     | request     | query length |
| ----- | ------- | ----------------------- | ----------- | ------------ |
| 1000  | 2553    | 3 routes (400 executed) | leaf edit   | 395          |
| 5000  | 10054   | 3 routes (814 executed) | leaf edit   | 888          |
| 10000 | 20054   | boot only (36 executed) | lazy load   | 49           |
| 10000 | 20054   | 3 routes (660 executed) | leaf edit   | 933          |
| 10000 | 20054   | 3 routes (660 executed) | shared edit | 938          |
| 10000 | 20054   | every route (all 20054) | leaf edit   | 3384         |

A tab that ran a few routes sends about 4/3 characters per member of
`e`, whatever the number count, and `f` holds only the factories of
modules it did not run and of `U`. A tab that ran most of a large app
sends `e` as a bitset of about `n / 6` characters, so it crosses 6000
characters at about 36,000 numbers.

Rejected: **bitsets only**. A bitset costs about `n / 6` characters
however few members it has. On the 10000 app a set that names a high
number is about 3300 characters as a bitset. So the tab that ran 3
routes would send `u`, `e` and `f` at up to 3300 characters each, while
the gap lists send 933 characters in all.

`encodeHave` builds each set as a bitset first. The bitset gives the
numbers in order, so neither form needs a sort. The runtime keeps the ids
of the factories of modules that did not run (`factoriesNotRun`), so `f`
does not walk every factory.

### 7. Patches carry only what the request lacks; the payload generation keeps the newest copy

`render_patch` (`hmr_stage.rs`) carries:

- each module of `U` that the client does not hold current
  (`!holds_current`)
- the static deps that `collect_unheld_sync_deps` finds, walking from
  every module of `U` on the current graph:
  - a dep in `e` and not in `U` stops the walk (its exports stay live)
  - a dep the client holds current is walked through, not carried
  - any other dep is carried and walked through

An id of `U` that is no longer in the graph is skipped. The client's
`canRun` then still fails, and it reloads.

A patch is self-contained: it answers one request, not "everything since
the last patch". So patches have no order among themselves. Vite's
`seq` still orders the pushes on one connection; a gap is a reload.

Payload layout:

```js
const __rolldown_payload__ = __rolldown_runtime__.beginPayload(5, 12);
__rolldown_payload__.catchUp([{gen:5,changedIds:["b.js"],staleIds:["b.js"]}]);
__rolldown_payload__.registerGraph({ids:["b.js","c.js"],localCount:1,edges:[[1]],nums:[4,9]});
//#region b.js
__rolldown_payload__.registerFactory("b.js", (function(__rolldown_module_id__) { … }));
//#endregion
```

- **Prelude.** `beginPayload(G, N)` is the first statement of every
  payload that is not a Reload body, also of one that carries nothing. `G`
  is the session's generation, read while the payload renders. `N` is the
  request's nonce `n`, left out when the request has none. The render
  cache keeps payloads without `N`, and the engine adds it to the
  returned code. The prelude is a line of its own with no mappings, so the
  sourcemap does not change.
- **Catch-up.** Optional, right after the prelude (principle 6).
- **Rows.** Optional. They carry no generation, no stamps and no epoch.
- **Factories.** One `//#region` per carried module, sorted by module id.
  The factory text never contains `G`.
- There is no tail statement: the client runs the update.

`__rolldown_payload__` is a binding of the payload module, so each
payload's calls carry its own `G`, and no runtime state is set and reset
between payloads.

**On the wire every number is a generation.** The server keeps a stamp
per module (`HmrSession.latest`) for `holds_current` and for the catch-up,
but no stamp goes to the client. Registration keeps the newest copy:
payloads can land out of render order, for example a lazy payload rendered
before an edit can land after the patch for that edit. The runtime keeps
`rowGens` and `factoryGens`, and drops a row or a factory from a payload
older than the one it holds or than the floor `markStale` set.

This is as exact as a stamp per module. Every floor a client sets is a
generation at which that module was stamped: a push's `gen`, or a
catch-up entry's `gen`. All renders and stamps run under the bundler
lock, so the stamp of `m` in a payload of generation `G` is the largest
stamp of `m` at or below `G`. For any floor `f`, `G >= f` holds exactly
when that stamp is `>= f`. When two copies have the same stamp, the newer
render wins, where stamps would let the later arrival win.

Example: `x` imports `y`. At gen 5, `y` adds `acceptExports`, so the row
of `x` now lists the names it imports from `y`, but `x` is not stamped.

```
P rendered at G=5: row of x has bindings for y   -> lands first
L rendered at G=4: row of x has no bindings      -> lands last
gens: 4 < 5, so L's row is dropped and P's row stays
```

An importer's factory also reads facts about each importee: its
`exports_kind` and whether it has a lazy export. These choose the
interop code (`__toESM`, `__toDynamicImportESM`). So when an edit
changes them, the update stamps every importer of that module too and
lists it in `staleIds`, even though the importer's own source did not
change. It does not add the importer to `changedIds`, so no client
re-runs it for this reason.

Example: `importer.js` imports `dep.js`, and an edit at gen 1 turns
`dep.js` from ESM into CommonJS. The push lists both in `staleIds`. A
client that holds `importer.js` drops it, and its next request gets the
new copy with the `__toESM` interop. A lazy payload that was rendered
before the edit (gen 0) still has the old `importer.js`, so the runtime
drops it when it lands late.

```mermaid
flowchart LR
  edit["edit at gen 1: dep.js ESM → CJS"] --> dep["dep.js — floor 1"]
  edit --> imp["importer.js — floor 1, __toESM interop"]
  late["late lazy payload rendered at gen 0: importer.js"] -. "0 < 1: dropped" .-> imp
```

Full-build chunks call `__rolldown_runtime__.registerGraph(delta)`
directly, with no generation. They run their code right away, so their
rows always replace the old ones. They reset only `rowGens`: a late stale
factory must still not install.

**Pulls before the rebuild.** Some tasks push an update and then rebuild
the output (`rebuildStrategy: 'always'`, or the recovery after a failed
rebuild). The rebuild holds the bundler lock for the whole build, and a
pull needs that lock. So the task first waits until no pull arrived for
50 ms, at most 500 ms, counted from when the consumer handled the push.
The pulls of that push then run before the rebuild. Details are in
[dev-engine/implementation.md](../dev-engine/implementation.md) ("Pulls
before the rebuild").

The name that holds an importee's namespace in a factory depends only on
the importer and the import record, not on the payload, so a factory's
text is the same in every payload that carries it (see
`hmr_import_binding_name` in `hmr_ast_finalizer.rs`).

**Render cache.** After one edit, many tabs pull the same modules. So
the engine renders each factory once and keeps it, together with the
last finished payloads (`HmrRenderCache`, `render_cache.rs`).

```mermaid
flowchart TD
  P["pull: carried modules, G, catch-up, rows"] --> K{"payload key kept?"}
  K -- yes --> R["return the kept code and map, with the request's nonce"]
  K -- no --> F["look up each factory by (stable id, stamp, render_inputs)"]
  F --> M["render the misses in parallel, keep them"]
  M --> J["join prelude, catch-up, rows, factories; keep the payload"]
```

A factory's text depends on:

- the module's own scanned AST. Its stamp covers it.
- the module's stable id
- for each import record, facts about the importee (`render_inputs`):
  - normal importee: id, stable id, `repr_name`, `exports_kind`, and
    whether it has a lazy export
  - external importee: id, stable id, `identifier_name`
  - an unresolved record
- the bundler options. They are fixed for the life of a `Bundler`.

The text contains no stamp, no `G`, no payload position and no session
number. So the keys are:

- **Factory key:** `(stable id, stamp, render_inputs hash)`. The cache
  keeps one entry per stable id, up to about 64 MiB. The least recently
  used entries go first.
- **Payload key:** `PayloadKey { generation, catch-up text, rows text,
  the factory keys in payload order }`. The cache keeps at most 8
  payloads and 32 MiB of their code and maps. The keys are not counted:
  their rows and catch-up text are also in the code, so a key is smaller
  than its payload. `G` is in the key because the prelude prints it:
  two pulls with the same rows and factories at another generation get
  different code. Every payload prepares its sourcemap for the one name
  `__rolldown_hmr_patch.js`, so the key has no file name.

The HMR stage fills the cache too. To drop the changed modules whose code
did not change, it renders them again after the merge. When it checks 32
modules or fewer this way, it renders them with sourcemaps and keeps the
factories under the new stamp, so the first pull after the push does not
render these modules again. The first pull still renders the modules
that skip this check (everything after an errored build, modules a
`hotUpdate` hook returned, and the modules a rebuild read again after an
HMR update), newly added modules, re-rendered importers and their unheld
static deps. A larger change
set (a branch switch) would build many maps that no pull needs. These
entries last until the next scan that reads the module again. With
`rebuildStrategy: 'always'`, and in the task that recovers from a failed
rebuild, that scan is the task's own rebuild, so a tab that pulls after it
renders them once more.

A scan that reads a module again can change it without a new stamp.
Example: an edit adds two empty lines at the top of `a.js`. The code
renders the same, so the HMR stage stamps nothing and pushes nothing. But
every line of the sourcemap moved, so a kept factory of `a.js` is wrong.
So:

- Before a partial scan, the cache drops the factories of every module
  the scan reads again (`HmrRenderCache::forget`):
  - the HMR stage: its changed modules, which include the files in
    `pending_rescans`
  - a partial build: its changed paths, `pending_rescans` and
    `pending_build_rescans`
  - the lazy route scan (`scan_lazy_routes`): nothing. Of the modules
    already in the graph, it reads again the proxies it lists and the
    marked modules it reaches, such as a target that is in the graph only
    as a marked module. No pull and no payload uses the factory of a
    proxy, because `requestLazy` runs the real module. The next point
    covers the marked modules.
- After each of these partial scans, the cache drops the factories of
  the modules of `ScanStageCache::fetch_when_reached` that the scan
  fetched again. Only the scan shows which ones it reaches. A lazy scan
  and a partial build move no stamp. The HMR stage moves the stamp only
  when the module's code changed, not when only its sourcemap changed.
  The HMR stage and `scan_lazy_routes` drop the modules that the scan
  output holds. A partial build drops the modules whose source string is
  a new one after the build (`Bundler::after_marked_modules_refetch`).
  Example: `b.js` is marked, and a tab pulled it before, so its factory
  is kept. `b.js` is saved, and before its watch event runs, a tab visits
  a new route that imports `b.js`. The scan of that route fetches the new
  `b.js` under the old stamp.
- These clear the whole cache:
  - a full scan, which reads every module again
  - `begin_hmr_full_reload`, which follows graph changes that no stamp
    records, such as a lost update
  - `set_hmr_epoch`, because stamps start again at 0 in a new session
- Every module that a scan reads again drops the kept payloads too, even
  when its factory is not in the cache: a payload can carry a factory too
  large to keep. A factory that a pull inserts or that leaves by eviction
  keeps them. The payload key names each factory's stamp and inputs, so
  a kept payload stays right until a scan reads one of its modules again.

In debug builds, every cache hit (a factory or a payload) is rendered
again and compared, code and sourcemap. The test suites run in debug
builds, so a key that misses an input fails a test, and the cache changes
no snapshot.

**Payload sourcemaps.** A payload has no file, so the
engine returns their map as JSON (`sourcemap: true`), and Vite links it
instead of inlining it: it keeps the maps it served lately
(`PayloadMapStore`, at most 256 maps and 64 MiB, the least recently used
go first) and adds `//# sourceMappingURL=<base>__rolldown_payload_map_<id>.map`.
The browser downloads a map only when devtools asks for it. The URL sits
next to the output files, because the map names its sources relative to
the out dir. A map that was dropped is no longer served (Vite answers
404, or the SPA fallback page): devtools shows the code without its
sources.

- Pulls with lazy targets and the other pulls have one store each (ids
  `l<n>` and `p<n>`). Vite reads `l` from the query after it resolved a
  token. A lazy payload's code runs for as long as the page uses its
  route, so many patches must not drop its map.
- The module runner keeps a payload's map until the runtime releases the
  payload (`hooks.onPayloadReleased(url)`), so a later, smaller payload
  for the same route does not drop the map of the code an earlier one
  brought. The runtime records which pull installed each factory, by the
  nonce the prelude passes, and which pull's factory ran each module in
  the module cache. It releases a payload once its import settled and
  nothing from it is left: no factory it installed is installed (a newer
  payload replaced it, or `markStale` dropped it), and no module that one
  of its factories ran is still in the module cache. A module stays in the
  cache after `markStale` drops its factory until an update runs it again,
  for example an importer that accepts the changed module. A closure that
  outlives its module, such as an event handler, is not tracked. A failed
  import is released when it settles. An error the hook throws is logged,
  because the release runs inside a payload, a push or an update. An import that ran no prelude with its nonce
  (a reload body, or a server that dropped `n`) is never released: the
  runtime cannot know what it installed, and a missed release only keeps
  a map. Two pulls can overlap (the module runner awaits a payload's
  external imports before its prelude runs), so "the payload that started
  last" would credit the wrong pull.
- A map that is already stored keeps its id. Tabs in the same state get
  the same payload, so N tabs cost one entry.

### 8. The runtime is a store; HMR judgment lives in the Vite client

`__rolldown_runtime__` (`DevRuntime`) holds graph rows, the module
cache, and the factory map, with lifecycle methods, read-only queries,
and the request helpers (listed under Related). It makes no boundary or
reload decisions. The walk, acceptance record, dispose/data, apply
queue, and reload decision live in `BundledDevHMRClient` on the Vite
side, connected through hooks (`createModuleHotContext`,
`onModuleCacheRemoval`, `onMissingFactory`, `onReloadNeeded`,
`onCaughtUp`). Reason: acceptance is
recorded where `accept()` executes — the hot context, a Vite object —
and the walk must read that record and the graph in one consistent
snapshot. Keeping both in one object means the walk can never pick a
boundary from static data that the module did not accept at runtime.

The runtime owns what the request needs, because it owns the stores the
request describes: `beginPayload`, `markStale`, `catchUp`, `canRun`,
`ensureRunnable`, `encodeHave` and `requestQuery`. The URL methods
`patchUrl(query)` and `haveUrl()` build the request URLs. Vite overrides
them for its base path. Its module runner overrides `importPatch` to load
through the runner, and sets `maxQueryLength` to `Infinity`. A full reload of the
runner replaces its runtime, and a request of the old runtime can still
be on the way. So the runner runs each payload against the runtime that asked
for it (`_importPayload` in `runner.ts`), and the hooks of a replaced
runtime do not ask for a reload. A runner without HMR gets no full
reload. So after a Reload answer or a missing factory, its next
`import()` replaces the runtime in the same way, and Vite builds the
output first when it is stale. The Node test client overrides
`importPatch` too.

The default client of `dev()` (`runtime-extra-dev-default.js`) is for
hosts that bring no client. It has no walk and no hooks: every push
reloads the page, and a Reload answer reloads it too. A page that already
reloaded for the same reason in the last 5 seconds (kept in
`sessionStorage`) does not reload again. It logs a warning and waits for
the next push, so a full build that keeps failing does not reload the
page forever. Its limits:

- It does not handle a closed socket, a reconnect, or a page restored
  from the back/forward cache. It also ignores the changes a catch-up
  brings (`notifyCaughtUp` does nothing without hooks). So a page that
  missed pushes while the same engine kept updating can run old code
  without a reload. A page of a restarted engine still reloads, because
  its epoch does not match.
- A reload gets new code only when the server rebuilds a stale output
  before it serves the page (`ensureLatestBuildOutput`).
- After it skips a repeated reload, the page waits for the next push. A
  page whose socket is closed then keeps its old code until the user
  reloads it.

Hosts that need more use their own client, as Vite does.

The runtime is a plain export (`rolldown/experimental/runtime`), and
Vite extends the class instead of patching it. The `vite:beforeUpdate`
and `vite:afterUpdate` listener payloads mirror bundleless Vite's
`js-update` entries, one per boundary, so plugin listeners keep working.
Rolldown's own tests carry a smaller copy of the Vite walk in
`crates/rolldown_testing/src/hmr-runtime.js`. It has partial accept
(`acceptExports`) like the Vite walk. It differs from it in three ways:

- a module with no executed importer ends the walk with a full reload,
  and the test client throws on it, because an executed fixture asserts
  hot updates. Vite's walk stops there and goes on with the update.
- it has no entry check (`findEntryWithoutBoundary`), which reloads when
  the update removes an entry that no boundary runs again
- it does not walk again when a module registers during the update
  (`registerCount`)

The integration harness runs it in a live Node client per fixture
(`crates/rolldown_testing/src/hmr_test_client.rs`): each push goes to the
client, each pull goes to `DevEngine::render_patch`, and the snapshot
records the decoded request and the patch. The client runs the catch-up
statement and the Reload body as a page does: the fixture option
`dev.lostPushSteps` keeps a push from the client, so its next pull has an
old `g` (`catch_up_after_lost_push`, `reload_after_lost_full_reload`). A
fixture that runs no client (`expectExecuted: false`) still gets one pull
per `Changed` update, made by the harness: it says it ran every module of
the last full build and holds no factories.

### 9. One factory shape — re-execution is module cache removal

The same factory code serves the first run and every re-run; the
runtime never emits a second variant. `initModule(id)` skips a module
already in the module cache and runs the factory otherwise. Whether a
module re-runs is decided by whether the updater first removed it from
the module cache: the HMR apply removes the update set (those re-run);
a lazy load removes nothing (shared modules are skipped). Rejected: a
per-payload re-run flag written into the generated code — that puts
runtime policy into codegen and cannot express "re-run this time, skip
next time".

A lazy `import()` goes through the same gate (`requestLazy`, see
[lazy-compilation/design.md](../lazy-compilation/design.md)). Removing
a module from the cache also forgets its cached lazy load, so a lazy
module edited after it loaded re-runs instead of being served from the
old promise.

`removeModuleCache` is also where cleanup lives: each removal runs the
module's `hot.dispose` with its `hot.data` object — for every removed
module, not only the boundary. This is the webpack-style whole-chain
dispose. Disposing only the boundary is a known leak; upstream confirmed
it was not intended. The `hot.data` object is kept, so the re-run module
reads what `dispose` stored in it, as in bundleless Vite.

### 10. The server shapes the changed set; it does not walk importers

The server has no importer walk and no accept data in its decisions. It
computes the changed set, stamps it, and pushes ids. Two steps shape the
changed set first. Both edit the seed only; the client-side decision is
unchanged.

- **The `hotUpdate` plugin hook** runs first. A plugin may replace the
  changed set for a file — a config file that affects many modules, a
  content file that is not a module at all. The hook runs only when the
  `experimental.devMode.hotUpdate` input option or the `dev.hotUpdate`
  option is on (off by default, see Unresolved Questions). Vite forwards
  `experimental.devMode` from the user config, but not `dev.hotUpdate`.
- **Unchanged-output suppression** runs second. If a module's rendered
  output is byte-identical before and after the rebuild, it is dropped
  from the changed set. A save with no effective change no longer
  re-runs the module and discards its state. When nothing is left to
  stamp, the update is `HmrUpdate::Noop`, the generation does not move,
  and no client needs to act. Three cases are never dropped: everything
  after an errored build (clients stuck on the error overlay must receive
  the recovery), modules a `hotUpdate` hook returned (the change may
  live outside the module's own code, so identical output proves
  nothing), and modules for which a rebuild read other content after an
  HMR update (the graph holds a save that no update made stale).

The rules of both steps are in
[dev-engine/implementation.md](../dev-engine/implementation.md).

```mermaid
flowchart LR
  A["file change"] --> H["hotUpdate hook may replace the changed set"]
  H --> S["drop modules whose rebuilt output is unchanged"]
  S --> T["stamp at gen N; keep the update for catch-up"]
  T --> P["push changedIds + staleIds + gen to every tab"]
  P --> M["client: markStale"]
  M --> W["client walks its own graph and live acceptance → U"]
  W --> N["nothing to run → done, no GET"]
  W --> R["ensureRunnable(U): GET with the have-set when code is missing"]
  R --> X["apply, or full reload"]
```

## Failure policy

Full reload is the fallback for these delivery and state failures:

- `canRun(U)` still false after two pulls
- a pull answered with Reload (principle 6)
- a failed patch import of an update: a compile error (HTTP 500) or a
  network error
- `seq` gap
- no executed importer on the walk
- an `invalidate()` walk that returns to its caller
- a boundary inside an import cycle that throws on re-run (the cycle's
  execution order cannot be recovered; same rule as bundleless Vite)
- a factory missing at `initModule` time: the runtime calls
  `hooks.onMissingFactory(id)` before it throws `MissingFactoryError`,
  and the Vite hook requests a reload. `requestLazy` does the same when
  the module is still not runnable after two pulls, and
  `loadDynamic` when its target is still not runnable after two pulls.
  The first run of a wrapped module whose body a push dropped, before
  the client pulled the new code, ends here too (see "Wrapped modules
  that did not run").

A failed lazy load or a failed `loadDynamic` pull is not on this list.
It rejects the user's `import()` and does not reload, like a failed
`import()` in bundleless Vite.

A factory that throws outside a cycle stays in the module cache
(principle 1). The throw is the application's own runtime error: HMR
does not classify or recover from it. The apply queue logs it as a
failed update, and the next edit re-runs the module normally.

The client does not reload itself for HMR failures. It sends
`vite:bundled-dev:reload-needed` with the reason. The server sends
`full-reload` to that client only, debounced, and holds it while a
build error is on screen so the overlay is not replaced by a broken
page. One exception: on the first update after the page loaded with a
build error already on screen, the shared Vite client hook
(`clearOverlayOrReloadOnFirstUpdate`) reloads directly, because the
page never fully loaded.

An update clears the error overlay only when it is newer than the
error. A pull can wait behind the next build, and when that build fails,
its error reaches the page before the older update is applied. So when
an error arrives, the Vite client keeps the newest generation it knows
(`recordError`), and an update at or below it leaves the overlay and the
first-update reload alone.

The engine emits a full reload on its own only when the graph must be
rebuilt from scratch: a tsconfig change, an update that failed after
it merged its edit into the graph, so no client received the edit, or a
file change after a failed full build left no graph to patch
(`bundling_task.rs`). Modules can change on this path with no stamp. So
before the reload goes out, the session advances the generation, drops
the kept updates, and refuses any `g` below the new generation
(`begin_hmr_full_reload`). A tab that still runs the older output gets
Reload from its next request instead of a patch built on wrong stamps.

Until the lost update is recovered, a pull with no lazy routes gets
Reload, and the first such pull starts the recovery
(`DevEngine::render_patch`, see
[dev-engine implementation](../dev-engine/implementation.md#the-lost-update-window)).
A pull with lazy routes is still served, and then starts the recovery.

The engine full reload adds 1 to the generation and sends no push. So
the next push skips a generation, the client pulls with its old `g`, and
the server answers Reload (principle 4). A page that gets no later push
still runs the older output, so Vite keeps the reload pending until a
build succeeds, also across failed builds (`fullReloadPending` in
`bundledDev.ts`, tested in `bundledDev.spec.ts`).

Vite's server sends its own reload in two more places. Once after the
initial build, for the fallback page. And when a page request finds the
output stale or the last HMR stage failed
(`triggerBundleRegenerationIfStale`, called from the HTML middleware);
nothing happens until a client requests the page.

## Worked example

Chain `app → foo → bar → baz`, `foo` self-accepts. The page loaded the
entry chunk. Its rows gave the numbers `app=0, bar=1, baz=2, foo=3` and
epoch 7, and the server told the page that the output is at gen 0. The
entry chunk is scope-hoisted and registers no factories, so the client
holds none.

```mermaid
sequenceDiagram
  participant S as server
  participant B as browser
  Note over S,B: first edit of baz
  S->>S: stamp baz at gen 1, keep the update
  S->>B: push changedIds [baz], staleIds [baz], gen 1, seq 1
  B->>B: markStale([baz], 1) — knownGen 1
  B->>B: walk baz → bar → foo — foo self-accepted → U = {foo, bar, baz}
  B->>B: canRun(U) — no factories → pull
  B->>S: GET __rolldown_hmr_patch.js?s=7&g=1&u=bDg&e=bAQ&n=1
  S-->>B: rows + factories for bar, baz, foo
  B->>B: canRun(U) — true
  B->>B: removeModuleCache U → initModule(foo) re-runs the chain → accept fires
  B->>B: appliedGen 1
  Note over S,B: second edit of baz
  S->>B: push changedIds [baz], staleIds [baz], gen 2, seq 2
  B->>B: markStale([baz], 2) — drops the gen-1 factory of baz
  B->>B: same walk, same U — canRun fails on baz
  B->>S: GET __rolldown_hmr_patch.js?s=7&g=2&u=bDg&e=bAQ&f=bCg&n=2
  S-->>B: rows + factory for baz only
  B->>B: re-run U from the factories it holds
```

The first request, decoded:

| Key | Value | Set                                       |
| --- | ----- | ----------------------------------------- |
| `s` | `7`   | epoch 7                                   |
| `g` | `1`   | known generation 1                        |
| `u` | `bDg` | bitset byte `0b1110` → `{1, 2, 3}` = `U`  |
| `e` | `bAQ` | bitset byte `0b0001` → `{0}` = `app` only |
| `f` | —     | left out: no factories                    |
| `n` | `1`   | the nonce; the patch passes it back       |

The first patch (factory bodies left out):

```js
const __rolldown_payload__ = __rolldown_runtime__.beginPayload(1, 1);
__rolldown_payload__.registerGraph({ids:["bar.js","baz.js","foo.js"],localCount:3,edges:[[1],[],[0]],nums:[1,2,3]});
//#region bar.js
__rolldown_payload__.registerFactory("bar.js", (function(__rolldown_module_id__) { … }));
//#endregion
//#region baz.js
__rolldown_payload__.registerFactory("baz.js", (function(__rolldown_module_id__) { … }));
//#endregion
//#region foo.js
__rolldown_payload__.registerFactory("foo.js", (function(__rolldown_module_id__) { … }));
//#endregion
```

In the second request `f=bCg` (byte `0b1010` → `{1, 3}`): the client holds
current factories of `foo` and `bar`. On the server both have stamp 0,
which is at or below `g=2`, so the server does not carry them. The patch
shrinks to the changed module.

If the second request had said `g=1` (the gen-2 push was still on the
way), the patch would start with
`const __rolldown_payload__ = __rolldown_runtime__.beginPayload(2, 2);` and
`__rolldown_payload__.catchUp([{gen:2,changedIds:["baz.js"],staleIds:["baz.js"]}]);`.

## Unresolved Questions

- **Output that is only partly run** — `knownGen` counts the output as
  run once the first full-build rows set `epoch`. The output can still be
  only partly run then: a module waits on a top-level `await`, or the
  page has more module scripts. A push in that time raises `knownGen`,
  the walk skips the modules that did not run yet, and the update counts
  as applied. When those modules run later, they run the old full-build
  code, and `missedUpdate()` is false, so nothing catches up until the
  next edit of them.

- **CSS HMR** — CSS goes through the JS walk today: a style module
  re-runs and calls `updateStyle` through `import.meta.hot._internal`
  (untyped, marked TODO in `bundledDevClient.ts`). `hot.prune`, the
  `css-update` message, and module cache removal for styles are
  unspecified. `hot.prune` callbacks never run in FBM, because the
  server never sends a `prune` message.
- **`hotUpdate` gate** — the engine hook exists but stays off by default
  until file-to-module invalidation is complete (rolldown/rolldown#10714):
  the set a hook receives is not yet correct for query-variant modules.
  `experimental.devMode.hotUpdate` or `dev.hotUpdate` turns it on. Vite
  does not run its own `handleHotUpdate` / `hotUpdate` hooks in FBM yet.
- **Bundleless convergence (optional)** — bundleless Vite picks
  boundaries from static analysis; when the chosen module never
  registered a live `accept` callback, the update is dropped silently.
  Upgrading that to a reload would align the failure modes with FBM.

## Related

- [dev-engine/design.md](../dev-engine/design.md) — the dev engine that
  drives rebuilds and HMR updates
- [dev-engine/implementation.md](../dev-engine/implementation.md) — the
  step order inside `compute_hmr_update_for_file_changes` and
  `render_patch`
- [lazy-compilation/design.md](../lazy-compilation/design.md) — the
  `requestLazy` entry point; a lazy load is an ordinary pull with `l`
- Runtime API (`runtime-extra-dev-common.js`): lifecycle methods
  `registerGraph`, `registerFactory`, `registerModule`, `initModule`,
  `removeModuleCache`, `loadExports`, `requestLazy`, `loadDynamic`;
  request methods `beginPayload`, `setOutputGeneration`, `markStale`,
  `missedUpdate`, `catchUp`, `ensureRunnable`, `refetchDropped`,
  `reloadNeeded`, `encodeHave`, `requestQuery`, `pullPatch`,
  `importPatch`; request URLs `patchUrl`, `haveUrl`;
  read-only queries `getImporters`, `isEntry`, `isExecuted`,
  `hasFactory`, `canRun`; hooks `createModuleHotContext`,
  `onModuleCacheRemoval`, `onMissingFactory`, `onReloadNeeded`, `onCaughtUp`,
  `onPayloadReleased`
- Key code: `crates/rolldown_common/src/hmr/hmr_session.rs` (epoch,
  generation, stamps, numbers, catch-up),
  `crates/rolldown_common/src/hmr/client_have.rs` (the request format
  and its decoding limits),
  `crates/rolldown/src/hmr/hmr_stage.rs` (`render_patch`,
  `collect_unheld_sync_deps`),
  `crates/rolldown/src/hmr/module_graph_delta.rs`,
  `crates/rolldown_plugin_hmr/src/runtime/runtime-extra-dev-common.js`
  (the runtime store + executor),
  `crates/rolldown_testing/src/hmr-runtime.js` (test mirror of the walk)
- Vite side:
  - `packages/vite/src/shared/bundledDevHmr.ts` — the walk, apply
    queue, invalidate
  - `packages/vite/src/client/bundledDevClient.ts` and
    `packages/vite/src/module-runner/runner.ts` — runtime subclass +
    hooks, for the browser and for the module runner
  - `packages/vite/src/node/server/bundledDev.ts` — push broadcast with
    `seq`, reload requests, the Reload body; `renderPatch` resolves a
    token, fills in `g` when the query has none, and says whether the
    query has lazy targets
  - `packages/vite/src/node/server/middlewares/bundledDevPayload.ts` — the
    have-set POST route (`bundledDevHaveMiddleware`) and its token store
    (`HaveQueryStore`), the one pull route, the payload map route and its
    stores (`PayloadMapStore`); `packages/vite/src/node/ssr/fetchModule.ts`
    serves pulls to the module runner
