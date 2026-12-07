let resolve;
export const promise = new Promise((r) => {
  resolve = r;
});
export const open = () => resolve();
export const log = [];
