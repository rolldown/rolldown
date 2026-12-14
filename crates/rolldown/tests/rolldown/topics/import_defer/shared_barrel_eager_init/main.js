import defer * as t0 from './t0.js';
import defer * as t1 from './t1.js';
import defer * as t2 from './t2.js';
import defer * as t3 from './t3.js';
import defer * as t4 from './t4.js';

export const readTarget = (index) => {
  switch (index) {
    case 0:
      return t0.value;
    case 1:
      return t1.value;
    case 2:
      return t2.value;
    case 3:
      return t3.value;
    case 4:
      return t4.value;
  }
};
export const readAll = () => [t0.value, t1.value, t2.value, t3.value, t4.value];
