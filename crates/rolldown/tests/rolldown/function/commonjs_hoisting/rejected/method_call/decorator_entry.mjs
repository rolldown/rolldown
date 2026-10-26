// Node cannot parse decorators, so the test only counts the wrapper of this entry.
import decorator from './decorator.cjs';

console.log(JSON.stringify(decorator.read()));
