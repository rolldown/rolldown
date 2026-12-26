let builds = 0;

export default {
  input: 'index.js',
  output: { dir: 'dist' },
  plugins: [
    {
      name: 'test',
      writeBundle() {
        console.log(`[writeBundle ${++builds}]`);
      },
    },
  ],
};
