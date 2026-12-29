import type { BindingRenderedModule } from '../binding.cjs';
import type { RenderedModule } from '../types/rolldown-output';
import { defineOwnAccessor, defineOwnHiddenValue, ownGetter } from './define-own-property';

const kRenderedModule: unique symbol = Symbol('__rendered_module__');

interface RenderedModuleCarrier {
  readonly [kRenderedModule]: BindingRenderedModule;
}

const RENDERED_MODULE_CODE_DESC = ownGetter(function (this: RenderedModuleCarrier): string | null {
  return this[kRenderedModule].code;
});

const RENDERED_MODULE_LENGTH_DESC = ownGetter(function (this: RenderedModuleCarrier): number {
  return this[kRenderedModule].renderedLength;
});

const RENDERED_MODULE_EXPORTS_DESC = ownGetter(function (this: RenderedModuleCarrier): string[] {
  return this[kRenderedModule].renderedExports;
});

export function transformToRenderedModule(
  bindingRenderedModule: BindingRenderedModule,
): RenderedModule {
  const obj: object = {};
  defineOwnHiddenValue(obj, kRenderedModule, bindingRenderedModule);
  defineOwnAccessor(obj, 'code', RENDERED_MODULE_CODE_DESC);
  defineOwnAccessor(obj, 'renderedLength', RENDERED_MODULE_LENGTH_DESC);
  defineOwnAccessor(obj, 'renderedExports', RENDERED_MODULE_EXPORTS_DESC);
  return obj;
}
