import assert from 'node:assert/strict';
import {
  Component as C,
  PureComponent as P,
  createElement as Component,
  hasOwnProperty,
  toString,
  useState,
} from 'react';
import { jsx } from 'react/jsx-runtime';
import { jsxDEV } from 'react/jsx-dev-runtime';
import { c as reactC } from 'react/compiler-runtime';
import { flushSync } from 'react-dom';
import { createRoot } from 'react-dom/client';
import { mockComponent } from 'react-dom/test-utils';
import { augmentClass, flushSync as internalFlushSync } from 'react-dom/lib/SyntheticEvent.js';
import { c } from 'react-compiler-runtime';
import { useState as barrelUseState } from './barrel.js';

assert.equal(useState(42), 42);
assert.equal(Component('span'), 'span');
assert.equal(jsx('div'), 'div');
assert.equal(jsxDEV('p'), 'p');
assert.equal(reactC(2), 2);
assert.equal(flushSync(7), 7);
assert.equal(createRoot('root'), 'root');
assert.equal(c(3), 3);
assert.equal(barrelUseState(9), 9);
assert.throws(() => C({}), TypeError);
assert.throws(() => P({}), TypeError);
assert.equal(toString(), '[object Undefined]');
assert.throws(() => hasOwnProperty('createElement'), TypeError);
assert.equal(mockComponent(), undefined);
function CustomEvent() {}
assert.throws(() => augmentClass(CustomEvent), TypeError);
assert.equal(CustomEvent.getPooled, undefined);
assert.equal(internalFlushSync(), undefined);
