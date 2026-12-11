import vue from 'vue';
import { mjsDefault } from './first_mjs.mjs';
import { isVue3, late } from './demi.js';

globalThis.result = [mjsDefault.tag, vue.tag, late(), isVue3];
