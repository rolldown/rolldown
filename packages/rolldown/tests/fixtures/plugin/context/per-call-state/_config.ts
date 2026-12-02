import path from 'node:path';
import type { RolldownLog } from 'rolldown';
import { defineTest } from 'rolldown-tests';
import { expect } from 'vitest';

// The plugin contexts of hook calls share parts that are built once per plugin. Check that the
// call-specific parts still belong to each call, and that destructured log functions work.

const logs: string[] = [];
const metas = new Set<object>();

const short = (id: string | undefined) => (id ? path.basename(id) : id);
const tick = () => new Promise((resolve) => setTimeout(resolve, 10));

export default defineTest({
  sequential: true,
  config: {
    input: 'main.js',
    logLevel: 'debug',
    onLog(level, log: RolldownLog) {
      if (log.plugin === 'per-call-state') {
        logs.push(`${level}:${log.message}:${log.hook ?? ''}:${short(log.id) ?? ''}`);
      }
    },
    plugins: [
      {
        name: 'per-call-state',
        resolveId(source) {
          const { debug } = this;
          metas.add(this.meta);
          if (source === './a.js') debug('resolve a');
        },
        load(id) {
          const { info } = this;
          metas.add(this.meta);
          // Needs the native context, which a load context gets only when a method needs it.
          expect(this.getModuleInfo(id)?.id).toBe(id);
          if (id.endsWith('b.js')) info('load b');
        },
        async transform(code, id, meta) {
          const { warn, info } = this;
          metas.add(this.meta);
          expect('magicString' in meta && 'ast' in meta).toBe(true);
          expect(Object.keys({ ...meta })).toEqual(['moduleType', 'rawId', 'attributes']);
          if (id.endsWith('a.js') || id.endsWith('b.js')) {
            // Both calls are in flight here. Each log must still carry its own module id.
            await tick();
            warn(`transform ${short(id)}`);
            info({ message: `info ${short(id)}` });
            this.emitFile({ type: 'asset', name: `${short(id)}.txt`, source: code });
          }
        },
        renderChunk() {
          const { warn } = this;
          metas.add(this.meta);
          warn('render');
        },
      },
    ],
  },
  afterTest(output) {
    for (const meta of metas) {
      expect(meta).toMatchObject({ rollupVersion: '4.23.0', watchMode: false });
    }
    expect(logs.sort()).toEqual([
      'debug:resolve a::',
      'info:info a.js:transform:a.js',
      'info:info b.js:transform:b.js',
      'info:load b::',
      'warn:render::',
      'warn:transform a.js:transform:a.js',
      'warn:transform b.js:transform:b.js',
    ]);
    const assets = output.output.filter((o) => o.type === 'asset').map((o) => o.names[0]);
    expect(assets.sort()).toEqual(['a.js.txt', 'b.js.txt']);
  },
});
