import type { RolldownLog } from 'rolldown';
import { defineTest } from 'rolldown-tests';
import { expect } from 'vitest';

const warnings: RolldownLog[] = [];

export default defineTest({
  sequential: true,
  config: {
    experimental: {
      importDefer: true,
    },
    onLog(level, log) {
      if (level === 'warn') {
        warnings.push(log);
      }
    },
  },
  afterTest: async () => {
    // The validator accepts the option, and the build keeps the deferred evaluation, so it gives
    // no warning.
    expect(warnings.map((log) => log.code)).toStrictEqual([]);
    const m = await import('./dist/main.js' as string);
    // `dep.js` evaluates at the first access to `dep.value`, after `before` reads the log.
    expect(m.before).toStrictEqual([]);
    expect(m.value).toBe(1);
    expect(m.after).toStrictEqual(['dep']);
  },
});
