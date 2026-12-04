# Barrel Module

A barrel module exposes exports from several files through one import path.

```ts [src/index.ts]
export { countWords } from './words';
export { minutesToRead } from './reading-time';
```

A consumer can now import either function from the package entry. See [Lazy Barrel Modules](/in-depth/lazy-barrel-optimization) for how Rolldown handles large sets of re-exports.
