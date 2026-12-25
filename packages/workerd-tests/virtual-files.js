// Shared by the worker and by the native build that the suite compares it with.

/** Resolves and loads the modules of `files`; every other import stays external. */
export function virtualFiles(files) {
  return {
    name: 'virtual-files',
    resolveId(source, importer) {
      if (source in files) return source;
      if (importer && source.startsWith('.')) {
        const id = new URL(source, `file://${importer}`).pathname;
        for (const candidate of [id, `${id}.ts`, `${id}.tsx`, `${id}.js`]) {
          if (candidate in files) return candidate;
        }
      }
      return { id: source, external: true };
    },
    async load(id) {
      // An async hook: a JS turn between Rust calls.
      await Promise.resolve();
      return files[id] ?? null;
    },
  };
}

/** The fields of the outputs that the suite compares. */
export function plainOutput(output) {
  return output.map((item) =>
    item.type === 'chunk'
      ? { fileName: item.fileName, code: item.code, map: item.map && JSON.stringify(item.map) }
      : { fileName: item.fileName, source: String(item.source) },
  );
}
