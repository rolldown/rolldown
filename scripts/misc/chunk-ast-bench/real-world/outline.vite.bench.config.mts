// @ts-nocheck -- copied into the benchmarked project as vite.bench.config.mts; resolves there.
// Benchmark wrapper around the project's own config.
// RC_MODE=log    : count renderChunk calls per plugin and whether each returned code
// RC_MODE=noop   : additionally make every renderChunk hook return null (separates the hook's effect)
import base from './vite.config.mts';
import fs from 'node:fs';

const MODE = process.env.RC_MODE ?? '';
const stats: Record<string, { calls: number; returned: number; ms: number }> = {};

function instrument() {
  return {
    name: 'bench-rc-instrument',
    configResolved(config: any) {
      if (!MODE) return;
      for (const p of config.plugins) {
        const rc = p.renderChunk;
        if (!rc) continue;
        const handler = typeof rc === 'function' ? rc : rc.handler;
        const wrapped = async function (this: any, code: string, ...rest: any[]) {
          const s = (stats[p.name] ??= { calls: 0, returned: 0, ms: 0 });
          s.calls++;
          const t = performance.now();
          const r = await handler.call(this, code, ...rest);
          s.ms += performance.now() - t;
          const out = r == null ? null : typeof r === 'string' ? r : r.code;
          if (out != null) s.returned++;
          return MODE === 'noop' ? null : r;
        };
        if (typeof rc === 'function') p.renderChunk = wrapped;
        else p.renderChunk = { ...rc, handler: wrapped };
      }
    },
    closeBundle() {
      if (MODE)
        fs.writeFileSync(process.env.RC_OUT ?? 'rc-stats.json', JSON.stringify(stats, null, 1));
    },
  };
}

export default (env: any) => {
  const c = base(env);
  c.plugins = [...(c.plugins ?? []), instrument()];
  if (process.env.BENCH_MINIFY === '0') c.build = { ...c.build, minify: false };
  return c;
};
