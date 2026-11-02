let hydrating = false;
function set_hydrating(value) {
  hydrating = value;
}
function mismatch() {
  return hydrating;
}
const config = { mode: 'client', DEAD_unused: 'unused' };

export class Boundary {
  constructor() {
    if (hydrating) console.log('DEAD_constructor');
  }
  run() {
    if (mismatch()) {
      set_hydrating(false);
      console.log('DEAD_run');
      set_hydrating(true);
    }
    return 'run';
  }
  get anchor() {
    return hydrating ? 'DEAD_getter' : 'anchor';
  }
  set anchor(value) {
    if (hydrating) console.log('DEAD_setter', value);
  }
  static mode() {
    return config.mode;
  }
}

export const run = new Boundary().run();
export function component() {
  if (hydrating) console.log('DEAD_component');
  return 'component';
}
