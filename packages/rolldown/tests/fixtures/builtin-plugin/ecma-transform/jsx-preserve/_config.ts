import { defineTest } from 'rolldown-tests';
import { getOutputChunk } from 'rolldown-tests/utils';
import { viteTransformPlugin } from 'rolldown/experimental';
import { expect } from 'vitest';

export default defineTest({
  config: {
    input: './main.tsx',
    transform: { jsx: 'preserve' },
    plugins: [viteTransformPlugin({ root: __dirname, transformOptions: { jsx: 'preserve' } })],
  },
  afterTest(output) {
    const chunk = getOutputChunk(output)[0];
    expect(chunk.code.replace(/\s+/g, '')).toBe(
      '//main.tsxconstButton=(props)=><button>{props.label}</button>;constApp=()=><Buttonlabel="hi"/>;export{App};',
    );
  },
});
