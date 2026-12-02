export default (args) => {
  console.log(`[config] silent: ${args.silent}`);
  return {
    input: 'index.js',
    output: { dir: 'dist' },
    onLog(level, log, defaultHandler) {
      console.log(`[onLog] ${level}: ${log.code}`);
      defaultHandler(level, log);
    },
    plugins: [
      {
        name: 'test',
        buildStart() {
          this.info('info from plugin');
          this.warn('warning from plugin');
        },
      },
    ],
  };
};
