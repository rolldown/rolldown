const b = await import('./b.js');
globalThis.events.push(`main:${b.b}`);
