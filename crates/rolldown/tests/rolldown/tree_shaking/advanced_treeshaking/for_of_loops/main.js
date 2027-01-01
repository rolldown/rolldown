globalThis.log = [];
const log = (msg) => globalThis.log.push(msg);
function task(input) {
  log(`DEAD_task: ${input}`);
}

for (let input of ['default', 'enqueue', 'drop']) {
  task[input] = () => {
    task(input);
  };
}

function registry() {}

// Keep evaluation of the base even when the class loses its last reference.
const Stream = class extends (log('LIVE_base'), Object) {
  parse() {
    return 'DEAD_stream';
  }
};
for (let event of ['DEAD_open', 'error', 'close']) {
  if (event === 'error') continue;
  const key = `on${event}`;
  Object.defineProperty(Stream.prototype, key, {
    get() {
      return this.parser[key];
    },
    configurable: true,
  });
}

export function main() {
  for (const key of ['a', 'b']) {
    registry[key] = 'DEAD_registry';
  }
  for (const char of 'DEAD_chars') {
  }
  return 1;
}

const items = ['LIVE_grow'];
for (const item of items) {
  if (items.length < 3) items.push(item);
}
