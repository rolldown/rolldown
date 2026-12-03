import { RUNTIME_MODULE_ID } from 'rolldown';
import { expect, test } from 'vitest';
import { buildCase, runRoot } from '../src/inline-common-chunks/harness';

test('keeps the names of runtime declarations added by a transform plugin', async () => {
  const built = await buildCase('keep-names-runtime-transform', 'off', {
    input: { main: 'main.js' },
    modules: {
      'main.js': `
        export function pluginCallback() { return 'entry'; }
        export class PluginWidget {}
        console.log(pluginCallback(), PluginWidget.name);
      `,
    },
    inputOptions: { transform: { target: 'es2018' } },
    output: { keepNames: true },
    plugins: [
      {
        name: 'add-runtime-declarations',
        transform(code, id) {
          if (id === RUNTIME_MODULE_ID) {
            return (
              code +
              `
            export function pluginCallback() { return pluginCallback.name; }
            export class PluginWidget {}
            queueMicrotask(() => globalThis.__log(pluginCallback(), PluginWidget.name));
          `
            );
          }
        },
      },
    ],
  });

  const { logs, error } = runRoot(built, 'main.js');
  expect(error).toBeNull();
  expect(logs).toEqual(['pluginCallback:string PluginWidget:string']);
});
