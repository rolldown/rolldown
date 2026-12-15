import { Header } from './components/index.js';

import('./routes/chart.js').then((module) => console.log(Header(), module.default));
import('./routes/editor.js').then((module) => console.log(module.default));
