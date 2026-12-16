import assert from 'node:assert/strict';
import { Component as C, PureComponent as P, createElement as Component, useState } from 'react';
import { jsx } from 'react/jsx-runtime';
import { flushSync } from 'react-dom';
import { mockComponent } from 'react-dom/test-utils';
import { c } from 'react-compiler-runtime';
import { useState as barrelUseState } from './barrel.js';

assert.equal(useState(42), 42);
assert.equal(Component('span'), 'span');
assert.equal(jsx('div'), 'div');
assert.equal(flushSync(7), 7);
assert.equal(c(3), 3);
assert.equal(barrelUseState(9), 9);
assert.throws(() => C({}), TypeError);
assert.throws(() => P({}), TypeError);
assert.equal(mockComponent(), undefined);
