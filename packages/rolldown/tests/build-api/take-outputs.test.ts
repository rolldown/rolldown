import { type Plugin, rolldown } from 'rolldown';
import { expect, test } from 'vitest';
import type { BindingOutputs } from '../../src/binding.cjs';
import { takeOutputs } from '../../src/utils/plain-output-data';

// The outputs as a wasm `build()` returns them: moved out of the binding objects.
async function takeMaps(plugin?: Plugin) {
  const bundle = await rolldown({
    input: 'entry',
    plugins: [
      {
        name: 'virtual',
        resolveId: (id) => (id === 'entry' ? id : null),
        load: (id) => (id === 'entry' ? 'export const a = 1;' : null),
      },
      plugin,
    ],
  });
  const result = await bundle.generate({ sourcemap: true });
  await bundle.close();
  const { bindingOutputs } = result as unknown as { bindingOutputs: BindingOutputs };
  const { chunks, assets } = takeOutputs(bindingOutputs);
  const asset = assets.find((asset) => asset.getFileName() === 'entry.js.map')!;
  return { map: chunks[0].getMap(), asset: asset.getSource().inner };
}

test('a taken chunk map is the string of its `.map` asset', async () => {
  const { map, asset } = await takeMaps();
  expect(typeof asset).toBe('string');
  expect(map).toBe(asset);
});

test('a taken chunk map that a hook replaced is the new map', async () => {
  const { map } = await takeMaps({
    name: 'replace map',
    generateBundle(_, bundle) {
      const chunk = bundle['entry.js'];
      if (chunk.type === 'chunk') chunk.map = { ...chunk.map!, names: ['replaced'] };
    },
  });
  expect(map).toMatchObject({ names: ['replaced'] });
});

test('a taken chunk map is not a `.map` asset that a hook changed', async () => {
  const { map } = await takeMaps({
    name: 'change asset',
    generateBundle(_, bundle) {
      const asset = bundle['entry.js.map'];
      if (asset.type === 'asset') asset.source = '{}';
    },
  });
  expect(map).toMatchObject({ version: 3, mappings: expect.any(String) });
});
