globalThis.ok = !!globalThis.ready;
(globalThis.order ??= []).push(`check ${globalThis.ok}`);
