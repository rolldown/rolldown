const text =
  'alpha bravo charlie delta echo foxtrot golf hotel india juliett kilo lima mike november oscar papa quebec romeo sierra tango uniform victor whiskey xray yankee zulu amber basalt cobalt dune ember fjord granite harbor island jasper kestrel lagoon meadow nectar orchid pepper quartz raven saffron thistle umber violet willow zephyr acorn birch cedar dogwood elm fir ginkgo hazel ironwood juniper larch maple nutmeg oak pine quince redwood spruce teak walnut';
const words = text.split(' ');
export function lib() {
  let total = 0;
  for (const word of words) total += word.length;
  return words[total % words.length];
}
