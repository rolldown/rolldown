// A top-level binding with that name in the same module.
class SyntaxError {}
export const LocalError = SyntaxError;
export const loadNextToClass = () => import.source('./dep.js');
