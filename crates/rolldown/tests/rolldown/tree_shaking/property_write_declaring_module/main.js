import Default, { Klass, object, func, Renamed, bare } from './source.js';
import { renamedByBarrel, viaStar } from './barrel.js';
import * as ns from './source.js';

export function read() {
  return [
    Klass.label,
    object.value,
    object.nested.deep,
    object.quoted,
    func.meta,
    Renamed.label,
    Default.label,
    renamedByBarrel.value,
    viaStar.value,
    ns.viaNamespace.value,
    Object.values(bare)[0],
  ];
}
