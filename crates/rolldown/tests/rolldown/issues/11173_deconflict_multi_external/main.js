import { computed } from 'vue';
import { debounce, isVue3, localValues, ref } from './demi.js';

globalThis.result = [ref(1), computed(2), debounce(3), ...localValues, isVue3];
