import { defineTest } from 'rolldown-tests';
import { bundleAnalyzerPlugin } from 'rolldown/experimental';
import type { OutputAsset, RolldownLog } from 'rolldown';
import { expect } from 'vitest';

const warnings: RolldownLog[] = [];

export default defineTest({
  config: {
    plugins: [bundleAnalyzerPlugin()],
    onLog(level, log) {
      if (level === 'warn') warnings.push(log);
    },
  },
  async afterTest(output) {
    expect(warnings).toMatchObject([
      {
        plugin: 'builtin:bundle-analyzer',
        message:
          "`bundleAnalyzerPlugin` is deprecated. Use `devtools: { mode: 'report' }` for build reports.",
      },
    ]);
    const asset = output.output.find(
      (o): o is OutputAsset => o.type === 'asset' && o.fileName === 'analyze-data.json',
    );
    expect(asset).toBeDefined();
    const data = JSON.parse(asset!.source as string);
    expect(data.meta.bundler).toBe('rolldown');
    expect(data.meta.timestamp).toBeTypeOf('number');
    expect(data.chunks.length).toBeGreaterThan(0);
    expect(data.modules.length).toBeGreaterThan(0);
  },
});
