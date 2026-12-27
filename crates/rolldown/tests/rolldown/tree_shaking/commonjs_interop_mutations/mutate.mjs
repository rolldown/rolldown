import { forwarded } from './barrel.mjs';
import method from './method.cjs';
import cleared from './cleared.cjs';
import deleted from './deleted.cjs';

method.disable();
cleared.__esModule = false;
delete deleted.default;
delete forwarded.default;
