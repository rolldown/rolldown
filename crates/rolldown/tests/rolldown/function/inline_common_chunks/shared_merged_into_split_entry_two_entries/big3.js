const text =
  'karst lowland mesa nival oasis prairie quagmire ravine savanna tundra atoll bayou canyon esker fen gorge heath inlet jetty knoll ledge marsh notch outcrop plateau quarry reef shoal tor upland vale wadi xeric yardang zawn beige cerise denim ebony fawn gold henna indigo jade khaki lilac mauve navy ochre peach russet sepia taupe vanilla wheat alpha bravo charlie delta echo foxtrot golf hotel india juliett kilo lima mike november oscar';
const words = text.split(' ');
export function lib3() {
  let total = 0;
  for (const word of words) total += word.length;
  return words[total % words.length];
}
