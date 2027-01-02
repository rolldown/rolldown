import type { BindingRenderedModule } from '../binding.cjs';
import type { Extends, TypeAssert } from '../types/assert';
import type { RenderedModule } from '../types/rolldown-output';

const kRenderedModule: unique symbol = Symbol('__rendered_module__');

const RENDERED_MODULE_CODE_DESC: PropertyDescriptor = {
  get(this: { [kRenderedModule]: BindingRenderedModule }): RenderedModule['code'] {
    return this[kRenderedModule].code;
  },
  enumerable: true,
  configurable: true,
};

const RENDERED_MODULE_LENGTH_DESC: PropertyDescriptor = {
  get(this: { [kRenderedModule]: BindingRenderedModule }): RenderedModule['renderedLength'] {
    return this[kRenderedModule].renderedLength;
  },
  enumerable: true,
  configurable: true,
};

const RENDERED_MODULE_EXPORTS_DESC: PropertyDescriptor = {
  get(this: { [kRenderedModule]: BindingRenderedModule }): RenderedModule['renderedExports'] {
    return this[kRenderedModule].renderedExports;
  },
  enumerable: true,
  configurable: true,
};

export function transformToRenderedModule(
  bindingRenderedModule: BindingRenderedModule,
): RenderedModule {
  type _ = TypeAssert<Extends<keyof RenderedModule, 'code' | 'renderedLength' | 'renderedExports'>>;
  const obj = {};
  Object.defineProperty(obj, kRenderedModule, {
    value: bindingRenderedModule,
    configurable: true,
  });
  Object.defineProperty(obj, 'code', RENDERED_MODULE_CODE_DESC);
  Object.defineProperty(obj, 'renderedLength', RENDERED_MODULE_LENGTH_DESC);
  Object.defineProperty(obj, 'renderedExports', RENDERED_MODULE_EXPORTS_DESC);
  return obj as RenderedModule;
}
