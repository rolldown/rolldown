# Build Diagnostics

## Fail CI on a diagnostic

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

`defaultHandler('error', log)` throws with the diagnostic’s original properties.
See the [available checks](/reference/InputOptions.checks) for diagnostics you can enable.

## Filter logs by plugin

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

The handler forwards every warning it receives and other messages from plugins whose names start with `notes-`.
[`logLevel`](/reference/InputOptions.logLevel) filters messages before [`onLog`](/reference/InputOptions.onLog) runs.
Set it to `'debug'` when investigating debug messages.
