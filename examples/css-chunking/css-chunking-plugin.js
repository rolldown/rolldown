import { basename, posix } from 'node:path';
import { RolldownMagicString } from 'rolldown';

// Walk the original static imports of one entry. A dynamic import starts a new list.
function collectStyles(context, root) {
  const seen = new Set();
  const styles = [];

  function visit(id) {
    if (seen.has(id)) return;
    seen.add(id);
    const info = context.getModuleInfo(id);
    if (!info) return;
    if (info.meta.cssChunking !== undefined) {
      styles.push(id);
      return;
    }
    for (const dependency of info.importedIds) visit(dependency);
  }

  visit(root);
  return styles;
}

// Keep X -> Y only if every X is followed by Y AND every Y is preceded by X.
// The reverse check rules out merging [X, Y] when another entry needs only Y.
function commonNeighbors(sequences) {
  const neighbors = new Map();
  for (const ids of sequences) {
    for (const [i, id] of ids.entries()) {
      const previous = ids[i - 1];
      const next = ids[i + 1];
      const pair = neighbors.get(id);
      if (!pair) {
        neighbors.set(id, { previous, next });
      } else {
        if (pair.previous !== previous) pair.previous = undefined;
        if (pair.next !== next) pair.next = undefined;
      }
    }
  }
  return neighbors;
}

function* runs(ids, neighbors) {
  let start = 0;
  for (let i = 1; i < ids.length; i++) {
    const left = ids[i - 1];
    const right = ids[i];
    if (neighbors.get(left).next === right && neighbors.get(right).previous === left) continue;
    yield ids.slice(start, i);
    start = i;
  }
  yield ids.slice(start);
}

// This function is inlined into each entry that needs styles.
function loadStyle(file, base) {
  return new Promise((resolve, reject) => {
    const link = document.createElement('link');
    link.rel = 'stylesheet';
    link.href = new URL(file, base).href;
    link.onload = resolve;
    link.onerror = () => reject(new Error('Failed to load ' + link.href));
    document.head.append(link);
  });
}

/** @returns {import('rolldown').Plugin} */
export function cssChunkingPlugin() {
  return {
    name: 'example:css-chunking',
    transform: {
      filter: { id: /\.css$/ },
      handler(css) {
        // Keep the CSS on the module graph. Empty proxies need no JS chunks.
        return { code: '', moduleType: 'js', moduleSideEffects: false, meta: { cssChunking: css } };
      },
    },
    renderBundle({ format }, bundle) {
      if (format !== 'es') {
        this.error('This example needs browser ES modules with top-level await.');
      }

      const entries = new Map();
      for (const chunk of Object.values(bundle)) {
        if (!(chunk.isEntry || chunk.isDynamicEntry) || !chunk.facadeModuleId) continue;
        const ids = collectStyles(this, chunk.facadeModuleId);
        if (ids.length) entries.set(chunk, ids);
      }
      const neighbors = commonNeighbors(entries.values());
      const assets = new Map();
      const edits = new Map();
      for (const [chunk, ids] of entries) {
        const files = [];
        for (const run of runs(ids, neighbors)) {
          const first = run[0];
          // Every entry that uses the first module has exactly the same run.
          if (!assets.has(first)) {
            const source = run.map((id) => this.getModuleInfo(id).meta.cssChunking).join('\n');
            const ref = this.emitFile({ type: 'asset', name: basename(first), source });
            assets.set(first, this.getFileName(ref));
          }
          files.push(posix.relative(posix.dirname(chunk.fileName), assets.get(first)));
        }

        // Append links synchronously in cascade order and await their loads in parallel.
        const load = `await Promise.all(${JSON.stringify(files)}.map(file => (${loadStyle})(file, import.meta.url)));\n`;
        edits.set(chunk.fileName, { code: new RolldownMagicString(chunk.code).prepend(load) });
      }
      return edits;
    },
  };
}
