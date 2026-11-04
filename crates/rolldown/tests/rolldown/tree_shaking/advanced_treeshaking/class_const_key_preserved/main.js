globalThis.log = [];
const log = (msg) => globalThis.log.push(msg);

const key = 'read';
class Early {
  [key]() {
    return later.flag ? 'LIVE_flag' : 'none';
  }
}
try {
  new Early().read();
} catch {
  log('LIVE_tdz');
}
const later = { flag: 'LIVE_flag' };
log(new Early().read());

// The module throws when it defines the class, so the import rejects.
export const objectKeyThrows = import('./object-key.js').then(
  (ns) => typeof ns.ObjectKey !== 'function',
  (error) => error instanceof ReferenceError,
);
