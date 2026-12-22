const { foo } = await import('./lib.js');
const fooFromThen = await import('./lib.js').then((m) => m.foo);

export { foo, fooFromThen };
