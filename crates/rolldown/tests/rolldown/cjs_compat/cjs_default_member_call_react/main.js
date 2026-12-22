import assert from 'node:assert/strict';
import React from 'react';

assert.equal(React.useState(1), 1);
assert.equal(React.createElement('div'), 'div');
React.Component('props');
assert.equal(React.props, 'props');
