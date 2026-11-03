export const a = 1;
export const b = 2;
export const c = { inner: 3, other: 'DEAD_other' };
export const d = 4;
export function DEAD_unread() {
  return 'DEAD_unread';
}
export const DEAD_unread_object = { value: 'DEAD_unread_object' };
export { reexported, DEAD_reexported } from './other.js';
