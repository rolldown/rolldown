import { VALUE } from './constants.js';
import { EFFECT_VALUE } from './effectful-constant.js';

export const b = (x) => x ? (x && VALUE) : VALUE;
export const liveEffectValue = () => EFFECT_VALUE;
