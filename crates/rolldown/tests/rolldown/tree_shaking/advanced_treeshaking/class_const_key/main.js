const TypeId = '~effect/Fiber';

class Fiber {
  get [TypeId]() {
    return 1;
  }
  evaluate() {
    const next = DEAD_middleware.hook && DEAD_middleware.hook(this);
    if (next !== undefined) return 'DEAD_hook';
    return 'done';
  }
}

const DEAD_middleware = { hook: undefined };

export const result = new Fiber().evaluate();
