import './empty.js';
import { shared } from './shared.js';

globalThis.events.push(`a ${shared.count++}`);
