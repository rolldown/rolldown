import { Editor } from './editor.js';
import { onMount } from './lifecycle.js';

let hydrating = false;
function set_hydrating(value) {
  hydrating = value;
}

// The codemirror shape (rolldown#8195): only a callback that `onMount` never calls calls the
// function, and only the function refers to `Editor`.
export const component = () => {
  let DEAD_view;
  function DEAD_create(target) {
    DEAD_view = new Editor(target);
    return DEAD_view;
  }
  onMount(async () => {
    DEAD_view = DEAD_create('DEAD_target');
  });
  return 'component';
};

// Only a dead branch calls the function: in a function body, in a block, and in a `switch` case.
// The functions write `hydrating`. So without the option, the branches do not fold, and with the
// option, a walk of a function makes `hydrating` unknown.
export function render(key) {
  function DEAD_claim() {
    set_hydrating(false);
    return 'DEAD_claim';
  }
  if (hydrating) DEAD_claim();
  {
    function DEAD_block() {
      set_hydrating(false);
      return 'DEAD_block';
    }
    if (hydrating) DEAD_block();
  }
  switch (key) {
    case 0:
      function DEAD_case() {
        set_hydrating(false);
        return 'DEAD_case';
      }
      if (hydrating) DEAD_case();
  }
  return 'render';
}

// Two functions that only call each other, and async and generator functions.
export function chain() {
  function DEAD_a() {
    set_hydrating(false);
    return DEAD_b();
  }
  function DEAD_b() {
    return DEAD_a();
  }
  async function DEAD_async() {
    await DEAD_a();
  }
  function* DEAD_gen() {
    yield DEAD_b();
  }
  if (hydrating) {
    DEAD_a();
    DEAD_async();
    DEAD_gen();
  }
  return 'chain';
}
