const { run } = require('./story.js');

if (run() !== 'ok') throw new Error('run() returned ' + run());
