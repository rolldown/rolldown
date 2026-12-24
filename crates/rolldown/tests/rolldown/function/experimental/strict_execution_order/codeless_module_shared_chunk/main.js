export const load = (name) => (name === 'a' ? import('./a.js') : import('./b.js'));
