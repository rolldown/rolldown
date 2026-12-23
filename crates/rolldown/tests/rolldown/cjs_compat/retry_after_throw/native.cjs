exports.attempt = ++globalThis.cjsRetryAttempts;
if (!globalThis.cjsRetryReady) throw new Error('not ready');
