globalThis.log = [];
const log = (msg) => globalThis.log.push(msg);
const spreadable = {
  get [Symbol.isConcatSpreadable]() {
    log('LIVE_concat_getter');
    return false;
  },
};
[].concat(spreadable);

const withGetter = [];
Object.defineProperty(withGetter, 0, {
  get() {
    log('LIVE_flat_getter');
    return 1;
  },
  enumerable: true,
});
[withGetter].flat(2);

[[1]].flat({
  valueOf() {
    log('LIVE_flat_depth');
    return 1;
  },
});

const proxy = new Proxy(
  {},
  {
    get(target, key) {
      if (key === Symbol.isConcatSpreadable) log('LIVE_concat_proxy');
      return Reflect.get(target, key);
    },
  },
);
['x'].concat(proxy);

export const done = true;
