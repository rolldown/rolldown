// On the server, `onMount` never calls its callback.
export function onMount(callback) {
  globalThis.mounted = true;
}
