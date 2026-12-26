// Imports only `/plugins` and calls the binding at module scope, where workerd forbids random bytes.
import { replacePlugin } from '@rolldown/workerd/plugins';

const plugin = replacePlugin({ TEST: '1' });

export default {
  fetch: () => Response.json({ ok: true, result: plugin.name }),
};
