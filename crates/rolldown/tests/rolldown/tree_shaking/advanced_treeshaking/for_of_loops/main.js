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
