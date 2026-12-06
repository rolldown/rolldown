import { heavy, liveOther, livePartial } from './index.js';

globalThis.__issue11692Shared = {
  heavyVal: heavy(),
  loadOther: liveOther,
  loadPartial: livePartial,
};
