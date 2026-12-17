export * from 'vue';
export * from 'lodash-es';
const vue = globalThis.makeLocal('vue');
const lodash_es = globalThis.makeLocal('lodash');
export const localValues = [vue, lodash_es, `${vue}:${lodash_es}`];
export const isVue3 = true;
