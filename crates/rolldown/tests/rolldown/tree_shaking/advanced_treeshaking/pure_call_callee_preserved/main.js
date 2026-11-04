globalThis.log = [];
const log = (msg) => globalThis.log.push(msg);
// The analysis does not know the value of `schema`.
const schema = globalThis.schema ?? { pipe: (value) => value, Type: class {} };

const call = /*#__PURE__*/ schema.pipe(log('LIVE_argument'));
const instance = /*#__PURE__*/ new schema.Type(log('LIVE_new_argument'));

const holder = {
  get pipe() {
    log('LIVE_getter');
    return (value) => value;
  },
};
holder.pipe(1);

export const done = true;
