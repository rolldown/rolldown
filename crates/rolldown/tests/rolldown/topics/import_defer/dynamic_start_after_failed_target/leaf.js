// The evaluation of `target` failed, so a read of it throws the same error again: an evaluated
// module is ready (`ReadyForSyncExecution`). Node 26 throws a `TypeError` here instead.
try {
  globalThis.events.push(globalThis.readTarget());
} catch (error) {
  globalThis.events.push(error.message);
}
