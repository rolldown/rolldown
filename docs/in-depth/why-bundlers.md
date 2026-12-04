# Why Bundle JavaScript?

A browser can load ES modules directly. The files that make a package convenient to develop can still be expensive to load individually. If the browser has to fetch a module and parse its imports before it discovers the next dependency, the chain adds round trips even when each file is small.

## Pick a loading boundary

A static import makes sense for a formatter the page needs on every visit. Bundling the formatter with its caller removes a request, and tree shaking can discard the exports the caller never uses. Bundling also puts the formatter and its caller in one scope, which removes the import and export statements between them. Gzip and Brotli compress one combined file to fewer bytes than the same code split across many small files.

For an editor that opens on demand, [a dynamic import](/guide/code-splitting) gives the browser a separate file it can wait to fetch.

## Pick a caching boundary

Putting everything in one file saves requests on the first visit. Changing one line also changes the hash of the entire file. A shared chunk lets a returning visitor reuse an unchanged dependency when the entry changes. A chunk shared by too many features can also make the first page download code it never uses.

Use the per-entry initial load in a [build report](./build-report) to see which bytes each entry brings in. A browser measurement tells you whether a different split helped the first visit or the interaction you wanted to improve.
