export default {
  input: 'index.js',
  output: { dir: 'dist' },
  onLog(level, log, defaultHandler) {
    defaultHandler(log.code === 'EVAL' ? 'error' : level, log);
  },
};
