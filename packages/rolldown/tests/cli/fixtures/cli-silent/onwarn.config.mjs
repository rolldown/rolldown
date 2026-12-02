export default {
  input: 'index.js',
  output: { dir: 'dist' },
  onwarn(warning, defaultHandler) {
    console.log(`[onwarn] ${warning.code}`);
    defaultHandler(warning);
  },
};
