try {
  module.exports = require('./empty.cjs');
  (globalThis.log ||= []).push('try');
} catch {}
