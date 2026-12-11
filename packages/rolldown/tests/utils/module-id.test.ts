import { parseModuleId, stringifyModuleId } from 'rolldown/utils';
import { expect, test } from 'vitest';

test('stringifyModuleId', () => {
  expect(stringifyModuleId('/src/a.js', {})).toBe('/src/a.js');
  expect(stringifyModuleId('/src/a.json', { type: 'json' })).toBe(
    '/src/a.json?attributes=%7B%22type%22%3A%22json%22%7D',
  );
  // Key order does not matter.
  expect(stringifyModuleId('/src/logo.png', { type: 'image', size: '200' })).toBe(
    stringifyModuleId('/src/logo.png', { size: '200', type: 'image' }),
  );
  expect(stringifyModuleId('/src/icon.svg?raw', { type: 'text' })).toBe(
    '/src/icon.svg?raw&attributes=%7B%22type%22%3A%22text%22%7D',
  );
  expect(stringifyModuleId('/src/a.js', { ['__proto__']: 'string' })).toBe('/src/a.js');
  expect(stringifyModuleId('/src/a.json', { ['__proto__']: 'string', type: 'json' })).toBe(
    stringifyModuleId('/src/a.json', { type: 'json' }),
  );
  // The source phase marker comes before the attributes.
  expect(stringifyModuleId('/src/a.wasm', undefined, 'source')).toBe('/src/a.wasm?phase=source');
  expect(stringifyModuleId('/src/a.wasm?v=1', {}, 'source')).toBe('/src/a.wasm?v=1&phase=source');
  expect(stringifyModuleId('/src/a.wasm', { type: 'x' }, 'source')).toBe(
    '/src/a.wasm?phase=source&attributes=%7B%22type%22%3A%22x%22%7D',
  );
});

test('parseModuleId', () => {
  expect(parseModuleId('/src/a.json?attributes=%7B%22type%22%3A%22json%22%7D')).toEqual({
    rawId: '/src/a.json',
    attributes: { type: 'json' },
    phase: 'evaluation',
  });
  expect(parseModuleId('/src/icon.svg?raw&attributes=%7B%22type%22%3A%22text%22%7D')).toEqual({
    rawId: '/src/icon.svg?raw',
    attributes: { type: 'text' },
    phase: 'evaluation',
  });
  expect(parseModuleId('/src/a.wasm?phase=source')).toEqual({
    rawId: '/src/a.wasm',
    attributes: {},
    phase: 'source',
  });
  expect(
    parseModuleId('/src/a.wasm?v=1&phase=source&attributes=%7B%22type%22%3A%22x%22%7D'),
  ).toEqual({
    rawId: '/src/a.wasm?v=1',
    attributes: { type: 'x' },
    phase: 'source',
  });
  for (const id of [
    '/src/a.js?raw',
    'virtual?attributes=foo',
    'a?attributes=%7B%7D',
    'a?attributes=%7B%22type%22%3A1%7D',
    'a?attributes=%7B%22__proto__%22%3A%22string%22%7D',
    'a?attributes=%7b%22type%22%3a%22json%22%7d',
    // Only the form that `stringifyModuleId` builds has a phase.
    '/src/a&phase=source',
    '/src/a.wasm?v=1?phase=source',
    // A query that only ends with the marker text.
    '/src/a.wasm?xphase=source',
    '/src/a.wasm?v=1&xphase=source',
  ]) {
    expect(parseModuleId(id)).toEqual({ rawId: id, attributes: {}, phase: 'evaluation' });
  }
});
