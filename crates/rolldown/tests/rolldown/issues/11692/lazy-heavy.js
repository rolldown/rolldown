export default function LazyHeavy() {
  return import('./heavy.js');
}
