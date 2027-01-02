import * as exportsFallback from './exports_fallback.cjs';
import * as moduleFallback from './module_fallback.cjs';
import * as requireFallback from './require_fallback.cjs';
import * as requireIf from './require_if.cjs';
import * as exportsNoInit from './exports_no_init.cjs';
import * as exportsOverwrite from './exports_overwrite.cjs';
import * as exportsIf from './exports_if.cjs';
import * as exportsTypeof from './exports_typeof.cjs';
import * as cjsPkgExportsIf from './cjs_pkg/exports_if.js';
import * as cjsConditional from './cjs_conditional.cjs';
import { a as esmA, localExports } from './esm_with_var_exports.js';

export const results = {
  add: exportsFallback.add(1, 2),
  mul: moduleFallback.mul(3, 4),
  depValue: requireFallback.depValue,
  requireIfDep: requireIf.dep,
  ok: exportsNoInit.ok,
  overwriteKeys: Object.keys(exportsOverwrite.default),
  ifOk: exportsIf.ok,
  typeofOk: exportsTypeof.ok,
  cjsPkgIfOk: cjsPkgExportsIf.ok,
  condOk: cjsConditional.condOk,
  esmA,
  esmLocalExports: localExports.local,
};
