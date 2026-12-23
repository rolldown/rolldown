// The workerd bundle aliases `src/binding-magic-string.ts` to this stub: the real module changes
// `BindingMagicString.prototype` when it is evaluated, which needs a binding, and workerd has one
// only while an operation runs. Hooks get no `meta.magicString`, and `value instanceof
// RolldownMagicString` stays false, so hook results take the plain `{ code }` path.
import type { RolldownMagicString as RealRolldownMagicString } from '../binding-magic-string';

export const RolldownMagicString = class {
  constructor() {
    throw new Error(
      '@rolldown/workerd has no native MagicString. Use the `magic-string` package instead',
    );
  }

  static [Symbol.hasInstance](): boolean {
    return false;
  }
} as unknown as typeof RealRolldownMagicString;

export function createMagicString(): undefined {
  return undefined;
}
