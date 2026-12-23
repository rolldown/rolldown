import { rolldown } from 'rolldown';
import { bundleAnalyzerPlugin } from 'rolldown/experimental';
import { expect, onTestFinished, test } from 'vitest';
import { virtualPlugin } from '../src/inline-common-chunks/harness';
import { getOutputAsset } from '../src/utils';

test.each([false, true])(
  'Markdown TOC links to optimization suggestions only when present (grouped: %s)',
  async (grouped) => {
    const bundle = await rolldown({
      input: ['a.js', 'b.js'],
      plugins: [
        virtualPlugin({
          'a.js': `import 'dep-a.js'; console.log('entry a')`,
          'b.js': `import 'dep-b.js'; console.log('entry b')`,
          'dep-a.js': `console.log('dep a')`,
          'dep-b.js': `console.log('dep b')`,
        }),
        bundleAnalyzerPlugin({ format: 'md' }),
      ],
    });
    onTestFinished(() => bundle.close());

    const output = await bundle.generate({
      codeSplitting: grouped ? { groups: [{ name: 'deps', test: /^dep-/ }] } : true,
    });
    const lines = (getOutputAsset(output)[0].source as string).split('\n');
    expect(lines.includes('## Optimization Suggestions')).toBe(grouped);
    expect(lines.includes('- [Optimization Suggestions](#optimization-suggestions)')).toBe(grouped);
  },
);
