// The source module of the file `./add.wasm?rolldown-source`. The query is not a marker, so the
// id gets a second one, and the plugin reads `add.wasm`.
import source wasm from './add.wasm?rolldown-source';
// Externals keep the query as written.
import ext from 'pkg/a.js?rolldown-source';
import source extSource from 'pkg/b.wasm?rolldown-source';

export { wasm, ext, extSource };
