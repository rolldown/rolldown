import vueDefault from 'vue';
import { isVue3, ref } from './demi.js';

globalThis.result = [vueDefault.tag, ref(1), isVue3, vue];
