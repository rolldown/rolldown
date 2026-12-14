/**
 * A module id, or the raw id, the import attributes and the phase it is built from.
 *
 * @category Plugin APIs
 * @since 1.3.0
 */
export type UniqueModuleId =
  | string
  | { rawId: string; attributes?: Record<string, string>; phase?: 'evaluation' | 'source' };

const ATTRIBUTES_MARKER_LENGTH = '&attributes='.length;
const SOURCE_PHASE_MARKER = 'phase=source';

function querySeparator(id: string): '&' | '?' {
  return id.includes('?') ? '&' : '?';
}

/**
 * Builds the module id of `rawId` imported with `attributes`, in the source phase if `phase` is
 * `'source'`. Without attributes and the source phase it is `rawId` itself.
 *
 * @example
 * ```js
 * stringifyModuleId('/src/a.json', { type: 'json' });
 * // → '/src/a.json?attributes=%7B%22type%22%3A%22json%22%7D'
 * stringifyModuleId('/src/a.wasm', undefined, 'source');
 * // → '/src/a.wasm?phase=source'
 * ```
 *
 * @category Utilities
 * @since 1.3.0
 */
export function stringifyModuleId(
  rawId: string,
  attributes?: Record<string, string>,
  phase?: 'evaluation' | 'source',
): string {
  // The source phase marker comes before the attributes, as in the ids that Rolldown builds.
  const id = phase === 'source' ? `${rawId}${querySeparator(rawId)}${SOURCE_PHASE_MARKER}` : rawId;
  if (!attributes) return id;
  // Match ImportAttributes::from_entries. See internal-docs/import-attributes/implementation.md.
  const entries = Object.entries(attributes).filter(([key]) => key !== '__proto__');
  if (entries.length === 0) return id;

  const sorted = Object.fromEntries(entries.sort(([a], [b]) => (a < b ? -1 : a > b ? 1 : 0)));
  return `${id}${querySeparator(id)}attributes=${encodeURIComponent(JSON.stringify(sorted))}`;
}

/** Only the form that {@linkcode stringifyModuleId} builds counts. */
function stripSourcePhaseMarker(id: string): string | undefined {
  if (!id.endsWith(SOURCE_PHASE_MARKER)) return undefined;
  const rest = id.slice(0, -SOURCE_PHASE_MARKER.length);
  const rawId = rest.slice(0, -1);
  return rest.length > 0 && rest[rest.length - 1] === querySeparator(rawId) ? rawId : undefined;
}

/**
 * Splits a module id into the raw id, the import attributes and the phase it was built from.
 *
 * Only an id in the exact format that Rolldown uses is split. Any other id, e.g.
 * `virtual?attributes=foo`, is returned as the raw id with no attributes. See
 * [Module ids](https://rolldown.rs/in-depth/import-attributes#module-ids) for the format.
 *
 * @example
 * ```js
 * parseModuleId('/src/a.json?attributes=%7B%22type%22%3A%22json%22%7D');
 * // → { rawId: '/src/a.json', attributes: { type: 'json' }, phase: 'evaluation' }
 * parseModuleId('/src/a.wasm?phase=source');
 * // → { rawId: '/src/a.wasm', attributes: {}, phase: 'source' }
 * parseModuleId('/src/a.js?raw');
 * // → { rawId: '/src/a.js?raw', attributes: {}, phase: 'evaluation' }
 * ```
 *
 * @category Utilities
 * @since 1.3.0
 */
export function parseModuleId(id: string): {
  rawId: string;
  attributes: Record<string, string>;
  phase: 'evaluation' | 'source';
} {
  const { withoutAttributes, attributes } = splitAttributes(id);
  const rawId = stripSourcePhaseMarker(withoutAttributes);
  return rawId === undefined
    ? { rawId: withoutAttributes, attributes, phase: 'evaluation' }
    : { rawId, attributes, phase: 'source' };
}

function splitAttributes(id: string): {
  withoutAttributes: string;
  attributes: Record<string, string>;
} {
  const markerIndex = Math.max(id.lastIndexOf('?attributes='), id.lastIndexOf('&attributes='));
  if (markerIndex !== -1) {
    try {
      const withoutAttributes = id.slice(0, markerIndex);
      const attributes = JSON.parse(
        decodeURIComponent(id.slice(markerIndex + ATTRIBUTES_MARKER_LENGTH)),
      );
      if (
        typeof attributes === 'object' &&
        attributes !== null &&
        Object.values(attributes).every((value) => typeof value === 'string') &&
        stringifyModuleId(withoutAttributes, attributes) === id
      ) {
        return { withoutAttributes, attributes };
      }
    } catch {
      // Not encoded attributes, so the id is opaque.
    }
  }
  return { withoutAttributes: id, attributes: {} };
}

/** @internal */
export function normalizeUniqueModuleId(id: UniqueModuleId): {
  rawId: string;
  attributes: Record<string, string>;
  phase: 'evaluation' | 'source';
} {
  return typeof id === 'object'
    ? { rawId: id.rawId, attributes: id.attributes ?? {}, phase: id.phase ?? 'evaluation' }
    : parseModuleId(id);
}
