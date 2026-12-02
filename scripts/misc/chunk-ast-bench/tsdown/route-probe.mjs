// Route probe for tsdown builds: appends a plugin to every config that records, per build, what
// decides the chunk AST route (`ast_route_allowed` in chunk_ast_dce/mod.rs): output format,
// minification, addons, and the plugins with a `renderChunk` hook. Lines go to $ROUTE_OUT.
import fs from 'node:fs';

const flat = async (plugins) => {
  const out = [];
  for (const p of [].concat(await plugins ?? [])) {
    const v = await p;
    if (Array.isArray(v)) out.push(...(await flat(v)));
    else if (v) out.push(v);
  }
  return out;
};

export function routeProbe() {
  let hooked = [];
  return {
    name: 'route-probe',
    async options(options) {
      hooked = (await flat(options.plugins))
        .filter((p) => p.renderChunk && p.name !== 'route-probe')
        .map((p) => p.name);
    },
    outputOptions(o) {
      // A comment-only string banner/footer keeps the AST route (`complete_program`); intro,
      // outro and function addons do not.
      const commentOnly = (v) =>
        typeof v === 'string' && /^\s*(\/\*[\s\S]*?\*\/\s*|\/\/[^\n]*\n?\s*)*$/.test(v);
      const addons = ['banner', 'footer', 'intro', 'outro'].filter(
        (k) => o[k] != null && o[k] !== '' && !(['banner', 'footer'].includes(k) && commentOnly(o[k])),
      );
      const format = o.format ?? 'es';
      const minify = o.minify ?? false;
      const reasons = [];
      if (!minify) reasons.push('minify off');
      if (!['es', 'esm', 'module', 'cjs', 'commonjs'].includes(format)) reasons.push(`format ${format}`);
      if (hooked.length) reasons.push(`renderChunk: ${hooked.join(', ')}`);
      if (addons.length) reasons.push(`addons: ${addons.join(', ')}`);
      const line = {
        cwd: process.cwd(),
        dir: o.dir,
        entryFileNames: typeof o.entryFileNames === 'string' ? o.entryFileNames : undefined,
        format,
        minify,
        route: reasons.length ? 'text' : 'ast',
        reasons,
      };
      if (process.env.ROUTE_OUT) fs.appendFileSync(process.env.ROUTE_OUT, JSON.stringify(line) + '\n');
      return null;
    },
  };
}

export function withProbe(base) {
  const add = (c) => ({ ...c, plugins: [...[].concat(c.plugins ?? []), routeProbe()] });
  const map = (r) => (Array.isArray(r) ? r.map(add) : add(r));
  return typeof base === 'function' ? async (...a) => map(await base(...a)) : map(base);
}
