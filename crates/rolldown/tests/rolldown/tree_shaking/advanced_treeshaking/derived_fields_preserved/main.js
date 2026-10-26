globalThis.log = [];
const log = (msg) => globalThis.log.push(msg);
// The alias hides the callback from the `try` rule, so the walk of the callback checks it.
const attempt = (name, run) => {
  const call = run;
  try {
    call();
  } catch (error) {
    log(`${name}: ${error.name}`);
  }
};
class ProxyParent {
  constructor() {
    return new Proxy(
      {},
      {
        defineProperty(target, key, descriptor) {
          log('LIVE_proxy');
          return Reflect.defineProperty(target, key, descriptor);
        },
      },
    );
  }
}
class ProxyChild extends ProxyParent {
  x = 1;
}
new ProxyChild();

class FrozenParent {
  constructor() {
    return Object.freeze({});
  }
}
class FrozenChild extends FrozenParent {
  x = 1;
}
attempt('LIVE_frozen', () => new FrozenChild());

class EffectParent {
  constructor() {
    log('LIVE_parent');
    return {};
  }
}
class EffectChild extends EffectParent {
  x = 1;
}
new EffectChild();

export const done = true;
