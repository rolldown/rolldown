import assert from 'node:assert/strict';
import { send } from './dist/main.js';

assert.deepEqual(await send(), ['event', 'event-serde', 'event-serde']);
