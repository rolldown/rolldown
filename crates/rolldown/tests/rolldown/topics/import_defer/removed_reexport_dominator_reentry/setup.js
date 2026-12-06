import defer * as t2 from './t2.js';

globalThis.log = [];
globalThis.readT2 = () => {
  try {
    return t2.value;
  } catch (error) {
    return error.name;
  }
};
