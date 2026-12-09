// The source module of the file `./add.wasm?phase=source`. The query is not a marker, so the
// id gets a second one, and the plugin reads `add.wasm`.
import source wasm from './add.wasm?phase=source';
// Externals keep the query as written.
import ext from 'pkg/a.js?phase=source';
import source extSource from 'pkg/b.wasm?phase=source';

export { wasm, ext, extSource };
