import defer * as t from './t.js';

globalThis.events = [];
globalThis.readT = () => {
  try {
    return t.value;
  } catch (error) {
    return error.name;
  }
};
