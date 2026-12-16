// The workerd bundle aliases `src/binding-magic-string.ts` to this stub: the real module changes
// `BindingMagicString.prototype` when it is evaluated, which needs a binding, and workerd has one
// only while an operation runs. `value instanceof RolldownMagicString` stays false, so hook results
// take the plain `{ code }` path.
import type { RolldownMagicString as RealRolldownMagicString } from './binding-magic-string';

class UnsupportedWorkerdMagicString {
  constructor() {
    throw new Error(
      'MagicString is not supported in the workerd build yet; return `{ code }` from hooks instead',
    );
  }

  static [Symbol.hasInstance](): boolean {
    return false;
  }
}

export const RolldownMagicString: typeof RealRolldownMagicString =
  UnsupportedWorkerdMagicString as unknown as typeof RealRolldownMagicString;
