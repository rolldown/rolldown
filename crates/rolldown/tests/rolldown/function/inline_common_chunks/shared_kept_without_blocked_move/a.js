import './b.js';
const text =
  'orchid pepper quartz raven saffron thistle umber violet willow zephyr acorn birch cedar dogwood elm fir ginkgo hazel ironwood juniper larch maple nutmeg oak pine quince redwood spruce teak walnut arctic boreal coastal desert estuary forest glacier highland inland jungle karst lowland mesa nival oasis prairie quagmire ravine savanna tundra atoll bayou canyon esker fen gorge heath inlet jetty knoll ledge marsh notch outcrop plateau quarry reef shoal tor upland';
const words = text.split(' ');
export function a() {
  let total = 0;
  for (const word of words) total += word.length;
  return words[total % words.length];
}
globalThis.events.push('a ' + a());
