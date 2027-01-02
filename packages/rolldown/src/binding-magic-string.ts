import { BindingMagicString as NativeBindingMagicString } from './binding.cjs';
import { installRolldownMagicString } from './binding-magic-string-install.cjs';

// The native binding installs these wrappers itself when it loads, so they don't belong to (and
// keep alive) the realm that evaluates this module. WASI bindings leave it to us.
if (!Object.hasOwn(NativeBindingMagicString.prototype, 'isRolldownMagicString')) {
  installRolldownMagicString(NativeBindingMagicString);
}

export type ReplacementFunction = (substring: string, ...args: any[]) => string;

/**
 * @experimental
 */
export interface RolldownMagicString extends NativeBindingMagicString {
  /**
   * A property that indicates whether this is a RolldownMagicString instance.
   */
  readonly isRolldownMagicString: true;
  /**
   * Accepts a string or RegExp pattern with a string replacement (`$&`, `$$`,
   * and `$N` substitutions are supported), or a replacer function invoked like
   * `String.prototype.replace`.
   */
  replace(from: string | RegExp, to: string | ReplacementFunction): this;
  /**
   * Accepts a string or RegExp pattern (RegExp must have the global (`g`)
   * flag) with a string replacement, or a replacer function.
   */
  replaceAll(from: string | RegExp, to: string | ReplacementFunction): this;
}

type RolldownMagicStringConstructor = Omit<typeof NativeBindingMagicString, 'prototype'> & {
  new (...args: ConstructorParameters<typeof NativeBindingMagicString>): RolldownMagicString;
  prototype: RolldownMagicString;
};

/**
 * A native MagicString implementation powered by Rust.
 *
 * @experimental
 */
export const RolldownMagicString = NativeBindingMagicString as RolldownMagicStringConstructor;

/** `meta.magicString` of the `transform` and `renderChunk` hooks. The workerd build has none. */
export function createMagicString(code: string): RolldownMagicString | undefined {
  return new RolldownMagicString(code);
}
