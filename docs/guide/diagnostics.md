# Build Diagnostics

Use `checks` to choose which conditions Rolldown reports. Use `onLog` to decide how your tool handles a diagnostic. For example, a library can allow warnings locally and fail CI if it detects a circular dependency.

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

Enabling the check makes Rolldown report cycles. Forwarding the diagnostic at level `'error'` throws an error that retains the original diagnostic properties. Passing all other messages to `defaultHandler` keeps their normal formatting and severity.

## Focus on one plugin

When investigating a noisy build, use `getLogFilter` to select messages by their structured fields.

```ts
import { defineConfig } from 'rolldown';
import { getLogFilter } from 'rolldown/getLogFilter';

const fromNotes = getLogFilter(['plugin:notes-*']);

export default defineConfig({
  input: 'src/main.ts',
  onLog(level, log, defaultHandler) {
    if (level === 'warn' || fromNotes(log)) defaultHandler(level, log);
  },
});
```

This prints warnings from every plugin and other visible messages from plugins whose names start with `notes-`. `logLevel` filters messages before `onLog` runs. Set it to `'debug'` when investigating debug messages. [Available checks](/reference/InputOptions.checks) · [Log handling](/reference/InputOptions.onLog)
