import assert from 'node:assert/strict';

function check(enabled) {
  const first = () => {},
    second = function () {},
    Third = class {};
  if (enabled)
    var fourth = () => {},
      Fifth = class {};
  for (let i = 0; i < 1; i++) var sixth = function () {}, seventh = () => {};
  assert.deepEqual(
    [first, second, Third, fourth, Fifth, sixth, seventh].map((item) => item.name),
    ['first', 'second', 'Third', 'fourth', 'Fifth', 'sixth', 'seventh'],
  );
}

check(true);
