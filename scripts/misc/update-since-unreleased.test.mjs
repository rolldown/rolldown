import * as assert from 'node:assert/strict';
import { execFileSync } from 'node:child_process';
import * as fs from 'node:fs';
import * as os from 'node:os';
import * as path from 'node:path';
import { describe, test } from 'node:test';
import { fileURLToPath } from 'node:url';
import { replaceSinceUnreleased, updateSinceUnreleased } from './update-since-unreleased.mjs';

const SCRIPT_PATH = fileURLToPath(new URL('./update-since-unreleased.mjs', import.meta.url));

describe('replaceSinceUnreleased', () => {
  test('rewrites JSDoc @since unreleased variants and preserves CRLF', () => {
    const lfInput = [
      'export interface Opts {',
      '  /**\n   * A.\n   * @since unreleased\n   */\n  a?: boolean;',
      '  /**\n   * B.\n   * @since Unreleased\n   */\n  b?: boolean;',
      '  /**\n   * C.\n   * @since `unreleased`\n   */\n  c?: boolean;',
      '  /**\n   * D.\n   * @since unreleased */\n  d?: boolean;',
      '  /**\n   * E.\n   * @since unreleased @experimental\n   */\n  e?: boolean;',
      '  /**\n   * F.\n   * @since\n   * unreleased\n   */\n  f?: boolean;',
      '  /** Option description. @since unreleased */\n  g?: boolean;',
      '}',
    ].join('\n');

    const lf = replaceSinceUnreleased(lfInput, '1.5.0');
    assert.equal(lf.replacements, 7);
    assert.equal(lf.content, lfInput.replaceAll(/`unreleased`|unreleased/gi, '1.5.0'));

    const crlfInput = [
      '/** @since unreleased */',
      'export type A = string;',
      '  /** @inline @since Unreleased */',
      'export type B = string;',
      '/** @since `unreleased` @experimental */',
      'export type C = string;',
      'export type Union = /** @since unreleased */ "a" | "b";',
      '/**',
      ' * Multiline CRLF option.',
      ' * @since unreleased',
      ' */',
      'export type D = string;',
    ].join('\r\n');

    const crlf = replaceSinceUnreleased(crlfInput, '1.5.0-rc.1');
    assert.equal(crlf.replacements, 5);
    assert.equal(crlf.content, crlfInput.replaceAll(/`unreleased`|unreleased/gi, '1.5.0-rc.1'));
  });

  test('ignores strings, templates, regexes, non-JSDoc comments, prose, and code spans', () => {
    const input = [
      "const glob = 'src/**';",
      "const fake = '/** @since unreleased */';",
      'const re = /option `(.+?)` \\/** @since unreleased *\\//;',
      'const tpl = `\n/** @since unreleased */\n${`\n/** @since unreleased */\n`}\n`;',
      '// @since unreleased',
      '// /** @since unreleased */',
      '/* @since unreleased */',
      '/**/',
      '/***/',
      '/**',
      ' * Use `@since unreleased` for options not in a release yet.',
      ' * @since unreleased (planned)',
      ' * @since unreleased `planned`',
      ' * @since `unreleased` `planned`',
      ' * @since unreleased',
      ' * Continuation text makes this not a bare tag.',
      ' * @since 1.4.0',
      ' * @example',
      ' * ```ts',
      ' * // @since unreleased',
      ' * @since unreleased',
      ' * /**\n *  * @since unreleased\n *  *\\/',
      ' * ```',
      ' */',
      'export const x = 1;',
      '/** ```text\n * @since unreleased\n * ```\n */',
      'export const firstLineFence = 1;',
      '/** @remarks ```text\n * @since unreleased\n * ```\n */',
      'export const remarksFence = 1;',
      '/** Summary prose ```text\n * @since unreleased\n * ```\n */',
      'export const proseFence = 1;',
      '/** Summary `inline\n * @since unreleased`\n */',
      'export const inlineCode = 1;',
      '/** ~~~text\n * @since unreleased\n * ~~~\n */',
      'export const tildeFence = 1;',
      '/**\n * {@since unreleased}\n * \\@since unreleased\n */',
      'export const inlineAndEscaped = 1;',
      '/** See {@linkcode SomeOption | @since unreleased @experimental}. */',
      'export const inlineLinkOnly = 1;',
      '/** See {@linkcode SomeOption | @since unreleased @experimental}.\n * @since unreleased\n */',
      'export const inlineLinkLabel = 1;',
      '/** @remarks ```text\n * @since unreleased\n * ```\n * @since unreleased\n */',
      'export const remarksThenSince = 1;',
      '/** @since unreleased */',
      'export const y = 2;',
    ].join('\n');

    const { content, replacements } = replaceSinceUnreleased(input, '1.5.0');
    assert.equal(replacements, 3);
    assert.equal(
      content,
      input
        .replace(
          '.\n * @since unreleased\n */\nexport const inlineLinkLabel',
          '.\n * @since 1.5.0\n */\nexport const inlineLinkLabel',
        )
        .replace(
          ' * ```\n * @since unreleased\n */\nexport const remarksThenSince',
          ' * ```\n * @since 1.5.0\n */\nexport const remarksThenSince',
        )
        .replace(
          '\n/** @since unreleased */\nexport const y',
          '\n/** @since 1.5.0 */\nexport const y',
        ),
    );
  });

  test('rejects invalid versions', () => {
    assert.throws(() => replaceSinceUnreleased('/** @since unreleased */', 'v1.5.0'));
    assert.throws(() => replaceSinceUnreleased('/** @since unreleased */', 'unreleased'));
    assert.throws(() => replaceSinceUnreleased('/** @since unreleased */', '1.5.0+commit.abc'));
  });
});

describe('updateSinceUnreleased & CLI', () => {
  test('updates only .ts files recursively and preserves runtime template output', () => {
    const tmpDir = fs.mkdtempSync(path.join(os.tmpdir(), 'rolldown-since-'));
    try {
      const srcDir = path.join(tmpDir, 'src');
      const nestedDir = path.join(srcDir, 'options');
      const outsideDir = path.join(tmpDir, 'outside');
      fs.mkdirSync(nestedDir, { recursive: true });
      fs.mkdirSync(outsideDir, { recursive: true });

      const rootTs = path.join(srcDir, 'root.ts');
      const nestedTs = path.join(nestedDir, 'input.ts');
      const templateTs = path.join(nestedDir, 'template.ts');
      const unchangedTs = path.join(nestedDir, 'stable.ts');
      const dCts = path.join(srcDir, 'binding.d.cts');
      const outsideTs = path.join(tmpDir, 'target.ts');
      const outsideDirTs = path.join(outsideDir, 'nested.ts');

      fs.writeFileSync(rootTs, '/** @since unreleased */\nexport const root = 1;\n');
      fs.writeFileSync(nestedTs, '/**\n * @since unreleased\n */\nexport const opt = 2;\n');
      fs.writeFileSync(
        templateTs,
        'const s = `\n/** @since unreleased */\n`;\n/** @since unreleased */\nexport const x = 1;\nconsole.log(s.trim());\n',
      );
      fs.writeFileSync(unchangedTs, '/**\n * @since 1.4.0\n */\nexport const old = 3;\n');
      fs.writeFileSync(dCts, '/** @since unreleased */\nexport declare const native: number;\n');
      fs.writeFileSync(outsideTs, '/** @since unreleased */\nexport const outside = 1;\n');
      fs.writeFileSync(outsideDirTs, '/** @since unreleased */\nexport const outsideDir = 1;\n');
      fs.symlinkSync(outsideTs, path.join(srcDir, 'linked.ts'));
      fs.symlinkSync(outsideDir, path.join(srcDir, 'linked-dir'));

      const result = updateSinceUnreleased({ version: '1.5.0', dir: srcDir });
      assert.equal(result.totalReplacements, 3);
      assert.deepEqual(result.updatedFiles, [nestedTs, templateTs, rootTs]);
      assert.equal(
        fs.readFileSync(rootTs, 'utf8'),
        '/** @since 1.5.0 */\nexport const root = 1;\n',
      );
      assert.equal(
        fs.readFileSync(nestedTs, 'utf8'),
        '/**\n * @since 1.5.0\n */\nexport const opt = 2;\n',
      );
      assert.equal(
        execFileSync(process.execPath, [templateTs], { encoding: 'utf8' }).trim(),
        '/** @since unreleased */',
      );
      assert.equal(
        fs.readFileSync(dCts, 'utf8'),
        '/** @since unreleased */\nexport declare const native: number;\n',
      );
      assert.equal(
        fs.readFileSync(outsideTs, 'utf8'),
        '/** @since unreleased */\nexport const outside = 1;\n',
      );
      assert.equal(
        fs.readFileSync(outsideDirTs, 'utf8'),
        '/** @since unreleased */\nexport const outsideDir = 1;\n',
      );

      // Re-running via CLI is a clean no-op
      const stdout = execFileSync(
        process.execPath,
        [SCRIPT_PATH, '--version', '1.5.0', '--dir', srcDir],
        { encoding: 'utf8' },
      );
      assert.match(stdout, /No @since unreleased tags found/);

      // Rejects unknown CLI flags
      assert.throws(
        () =>
          execFileSync(process.execPath, [SCRIPT_PATH, '--version=1.5.0', '--unknown', '1'], {
            stdio: 'pipe',
          }),
        /Unknown option '--unknown'/,
      );
    } finally {
      fs.rmSync(tmpDir, { recursive: true, force: true });
    }
  });
});
