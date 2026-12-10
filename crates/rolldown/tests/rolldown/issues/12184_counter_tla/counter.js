export let count = await Promise.resolve(0);

export function increment() {
  count++;
}
