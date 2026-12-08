/**
 * Cross-platform styleText utility that works in both Node.js and browser environments
 * In Node.js, it uses the native `styleText` from `node:util`
 * In browser, it provides empty styling functions for compatibility
 */
import { styleText as nodeStyleText } from 'node:util';

type Args = typeof nodeStyleText extends (...arg: infer U) => any ? U : never;

export function styleText(...args: Args): string {
  if (import.meta.browserBuild === true) {
    return args[1];
  } else {
    const [format, text, options] = args;
    // Node 20 and Node 22 before 22.15 skip the stream check for an array of formats, so they
    // color text in pipes and with `NO_COLOR`. One format at a time is checked on every version.
    if (Array.isArray(format)) {
      return format.reduceRight((styled, item) => nodeStyleText(item, styled, options), text);
    }
    return nodeStyleText(format, text, options);
  }
}
