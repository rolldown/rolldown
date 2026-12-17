import defer * as deferred from './lib/def.mjs';
import * as ns from './reexp.mjs';

globalThis.result = [ns.foo, ns.cjsVal, globalThis.defRan || false];
globalThis.deferredResult = [deferred.foo, globalThis.defRan];
