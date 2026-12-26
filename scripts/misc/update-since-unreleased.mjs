// Replaces `@since unreleased` JSDoc tags in `packages/rolldown/src/**/*.ts` with the
// release version. Run from `.github/workflows/prepare-release.yml` when cutting a release.
//
// Usage: node scripts/misc/update-since-unreleased.mjs --version <semver> [--dir <path>]

import * as fs from 'node:fs';
import * as path from 'node:path';
import { fileURLToPath } from 'node:url';
import { parseArgs } from 'node:util';
import { parseSync } from 'oxc-parser';

const REPO_ROOT = fileURLToPath(new URL('../../', import.meta.url));
const DEFAULT_DIR = path.join(REPO_ROOT, 'packages/rolldown/src');
const SEMVER = /^\d+\.\d+\.\d+(?:-[0-9A-Za-z-]+(?:\.[0-9A-Za-z-]+)*)?$/;

// Matches a `@since` block tag whose sole value is `unreleased` or `` `unreleased` ``
// (same line or wrapped onto a following line), followed only by another `@tag` or `*/`.
const SINCE_TAG =
  /(^\/\*\*[ \t]*|^[ \t]*\*[ \t]*|[ \t\r\n])(@since(?:[ \t]+|[ \t]*\r?\n(?:[ \t]*(?:\*[ \t]*)?\r?\n)*[ \t]*(?:\*[ \t]*)?))(`unreleased`|unreleased)(?=(?:[ \t]+@[A-Za-z_][\w-]*|[ \t]*\*\/|[ \t]*\r?\n(?:[ \t]*(?:\*[ \t]*)?\r?\n)*[ \t]*(?:\*[ \t]*)?(?:@[A-Za-z_][\w-]*|\*\/)))/gim;

/**
 * Scans a backtick code span/fence starting at `start`.
 *
 * @param {string} block
 * @param {number} start
 * @returns {{ end: number, closed: boolean, ticks: number }}
 */
function scanBackticks(block, start) {
  let ticks = 0;
  while (block[start + ticks] === '`') ticks += 1;

  let j = start + ticks;
  while (j < block.length) {
    if (
      block[j] === '\\' &&
      j + 1 < block.length &&
      block[j + 1] !== '\n' &&
      block[j + 1] !== '\r'
    ) {
      j += 2;
    } else if (block[j] === '`') {
      let run = 0;
      while (block[j + run] === '`') run += 1;
      j += run;
      if (run === ticks) return { end: j, closed: true, ticks };
    } else {
      j += 1;
    }
  }
  if (ticks >= 3 && block.slice(start).includes('\n')) {
    return { end: block.length - 2, closed: true, ticks };
  }
  return { end: start + ticks, closed: false, ticks };
}

/**
 * Replaces backtick code spans/fences and TypeDoc inline tags (`{@...}`) with
 * non-whitespace NUL placeholders (preserving newlines and offsets) so examples
 * and link labels aren't matched as block tags while qualifiers stay non-empty.
 *
 * @param {string} block
 * @returns {string}
 */
function maskNonTagSpans(block) {
  let out = '';
  for (let i = 0; i < block.length;) {
    if (block[i] === '\\' && i + 1 < block.length) {
      out += block.slice(i, i + 2);
      i += 2;
      continue;
    }
    if (block[i] === '{' && /^\{\s*@[a-z][a-z0-9-]*(?=[\s}]|$)/i.test(block.slice(i))) {
      let j = i + 1;
      while (j < block.length - 2 && block[j] !== '}') {
        if (block[j] === '\\' && j + 1 < block.length - 2) {
          j += 2;
        } else if (block[j] === '`') {
          j = scanBackticks(block, j).end;
        } else {
          j += 1;
        }
      }
      const end = j < block.length - 2 ? j + 1 : block.length - 2;
      out += block.slice(i, end).replace(/[^\r\n]/g, '\0');
      i = end;
      continue;
    }
    if (block[i] !== '`') {
      out += block[i++];
      continue;
    }

    const { end, closed, ticks } = scanBackticks(block, i);
    const span = block.slice(i, end);
    out +=
      closed && !(ticks === 1 && /^`unreleased`$/i.test(span))
        ? span.replace(/[^\r\n]/g, '\0')
        : span;
    i = end;
  }
  return out;
}

/**
 * Replaces `@since unreleased` tags inside parsed JSDoc comments with `@since <version>`.
 *
 * @param {string} source
 * @param {string} version
 * @param {string} [fileName]
 * @returns {{ content: string, replacements: number }}
 */
export function replaceSinceUnreleased(source, version, fileName = 'file.ts') {
  if (!SEMVER.test(version)) {
    throw new Error(`Expected a semver version such as 1.5.0, received ${version}`);
  }

  /** @type {{ start: number, end: number }[]} */
  const edits = [];
  for (const comment of parseSync(fileName, source, { lang: 'ts' }).comments) {
    if (comment.type !== 'Block') continue;
    const block = source.slice(comment.start, comment.end);
    if (
      !block.startsWith('/**') ||
      !block.endsWith('*/') ||
      block.length < 5 ||
      block[3] === '*' ||
      block[3] === '/'
    ) {
      continue;
    }

    for (const match of maskNonTagSpans(block).matchAll(SINCE_TAG)) {
      const start = comment.start + match.index + match[1].length + match[2].length;
      edits.push({ start, end: start + match[3].length });
    }
  }

  if (edits.length === 0) return { content: source, replacements: 0 };

  let out = '';
  let cursor = 0;
  for (const { start, end } of edits) {
    out += source.slice(cursor, start) + version;
    cursor = end;
  }
  return { content: out + source.slice(cursor), replacements: edits.length };
}

/**
 * Recursively collects regular `.ts` files under `dir`, skipping symlinks.
 *
 * @param {string} dir
 * @returns {string[]}
 */
function collectTsFiles(dir) {
  /** @type {string[]} */
  const files = [];
  for (const entry of fs.readdirSync(dir, { withFileTypes: true })) {
    const fullPath = path.join(dir, entry.name);
    if (entry.isDirectory()) {
      files.push(...collectTsFiles(fullPath));
    } else if (entry.isFile() && entry.name.endsWith('.ts')) {
      files.push(fullPath);
    }
  }
  return files.sort();
}

/**
 * Rewrites `@since unreleased` JSDoc tags across all `.ts` files in `dir`.
 *
 * @param {{ version: string, dir?: string }} options
 * @returns {{ updatedFiles: string[], totalReplacements: number }}
 */
export function updateSinceUnreleased({ version, dir = DEFAULT_DIR }) {
  if (!SEMVER.test(version)) {
    throw new Error(`Expected a semver version such as 1.5.0, received ${version}`);
  }

  /** @type {string[]} */
  const updatedFiles = [];
  let totalReplacements = 0;

  for (const filePath of collectTsFiles(dir)) {
    const original = fs.readFileSync(filePath, 'utf8');
    if (!/@since/i.test(original)) continue;
    const { content, replacements } = replaceSinceUnreleased(original, version, filePath);
    if (replacements > 0 && content !== original) {
      fs.writeFileSync(filePath, content);
      updatedFiles.push(filePath);
      totalReplacements += replacements;
    }
  }

  return { updatedFiles, totalReplacements };
}

function main() {
  const { values } = parseArgs({
    options: { version: { type: 'string' }, dir: { type: 'string' } },
    strict: true,
    allowPositionals: false,
  });
  if (!values.version) throw new Error('Missing --version');

  const dir = values.dir ? path.resolve(values.dir) : DEFAULT_DIR;
  const { updatedFiles, totalReplacements } = updateSinceUnreleased({
    version: values.version,
    dir,
  });
  const formatPath = (/** @type {string} */ target) => {
    const rel = path.relative(REPO_ROOT, target);
    return rel && !rel.startsWith('..') && !path.isAbsolute(rel) ? rel : target;
  };

  if (totalReplacements === 0) {
    console.log(`No @since unreleased tags found in ${formatPath(dir)}.`);
    return;
  }
  console.log(
    `Updated ${totalReplacements} @since unreleased tag(s) to ${values.version} in ${updatedFiles.length} file(s):\n` +
      updatedFiles.map((file) => `  - ${formatPath(file)}`).join('\n'),
  );
}

if (process.argv[1] && path.resolve(process.argv[1]) === fileURLToPath(import.meta.url)) {
  try {
    main();
  } catch (error) {
    console.error(`::error::${error instanceof Error ? error.message : String(error)}`);
    process.exitCode = 1;
  }
}
