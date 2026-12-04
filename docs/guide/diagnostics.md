# Build Diagnostics

To warn about circular dependencies locally and fail CI on the same diagnostic, enable the check and handle its log code.

```ts [rolldown.config.ts]
import { defineConfig } from 'rolldown';

export default defineConfig({
  input: 'src/main.ts',
  checks: { circularDependency: true },
  onLog(level, log, defaultHandler) {
    if (process.env.CI && log.code === 'CIRCULAR_DEPENDENCY') {
      defaultHandler('error', log);
      return;
    }
    defaultHandler(level, log);
  },
});
```

`defaultHandler('error', log)` throws with the diagnostic’s original properties. Forward other messages at their original level.

## Focus on one plugin

When investigating a noisy build, use `getLogFilter` to select messages by their structured fields.

```ts
import { defineConfig } from 'rolldown';
import getLogFilter from 'rolldown/getLogFilter';

const fromNotes = getLogFilter(['plugin:notes-*']);

export default defineConfig({
  input: 'src/main.ts',
  onLog(level, log, defaultHandler) {
    if (level === 'warn' || fromNotes(log)) defaultHandler(level, log);
  },
});
```

This prints warnings from every plugin and other visible messages from plugins whose names start with `notes-`. `logLevel` filters messages before `onLog` runs. Set it to `'debug'` when investigating debug messages. [Available checks](/reference/InputOptions.checks) · [Log handling](/reference/InputOptions.onLog)
