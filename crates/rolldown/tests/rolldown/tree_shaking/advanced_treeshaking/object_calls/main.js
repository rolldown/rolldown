// A binding of an array or a class that only `Object.freeze` reads.
const heldArray = ['DEAD_held_array'];
Object.freeze(heldArray);
Object.freeze(heldArray);
class DEAD_held_class {
  method() {
    return 'DEAD_held_class_method';
  }
}
Object.freeze(DEAD_held_class);

export function main() {
  Object.freeze(['DEAD_freeze_array']);
  Object.freeze(function DEAD_freeze_function() {});
  Object.freeze(() => 'DEAD_freeze_arrow');
  Object.freeze(/DEAD_freeze_regexp/);
  Object.values({ x: 'DEAD_values' });
  Object.entries({ x: 'DEAD_entries' });
  Object.values(['DEAD_values_array']);
  Object.values('DEAD_values_string');
  new Set(Object.values({ x: 'DEAD_values_set' }));
  return 1;
}
