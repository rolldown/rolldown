// Direct `eval` makes Rolldown warn while it bundles this config.
// oxlint-disable-next-line no-eval
const input: string = eval('"index.js"');

export default {
  input,
  output: { dir: 'dist' },
};
