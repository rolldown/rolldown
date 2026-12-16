var fromVar = () => undefined;

// In a non-strict wrapper, Annex B also assigns these functions to the outer bindings.
if (globalThis.flag !== false) {
  function fromFunction() {
    'use strict';
    return this;
  }
  function fromVar() {
    'use strict';
    return this;
  }
  globalThis.keep = [fromFunction, fromVar];
}

// A hoisted declaration can also come after the implicit write.
function fromFunction() {}
exports.fromFunction = fromFunction;
exports.fromVar = fromVar;
