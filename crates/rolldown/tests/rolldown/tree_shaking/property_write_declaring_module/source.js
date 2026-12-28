export class Klass {}
Klass.label = 'class';

export const object = { nested: {} };
object.value = 1;
object.nested.deep = 2;
object['quoted'] = 3;

export function func() {}
func.meta = 'function';

class Later {}
Later.label = 'later';
export { Later as Renamed };

export default class Default {}
Default.label = 'default';

export const viaBarrel = {};
viaBarrel.value = 'barrel';

export const viaStar = {};
viaStar.value = 'star';

export const viaNamespace = {};
viaNamespace.value = 'namespace';

export const bare = {};
bare.value = 'bare';

export const unused = {};
unused.value = 'dropped';
