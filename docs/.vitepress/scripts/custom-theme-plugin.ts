// Reference: https://github.com/typedoc2md/typedoc-plugin-markdown/blob/typedoc-plugin-markdown%404.9.0/packages/typedoc-plugin-markdown/internal-docs/custom-theme.md

import fs from 'node:fs';
import path from 'node:path';
import {
  Converter,
  DeclarationReflection,
  ReflectionKind,
  type Application,
  type Comment,
  type Reflection,
  type SomeType,
} from 'typedoc';
import {
  type MarkdownPageEvent,
  MarkdownTheme,
  MarkdownThemeContext,
} from 'typedoc-plugin-markdown';

const symbolSubpathMap = new Map<number, string>();
const optionPaths = new Map<number, Set<string>>();

function collectOptionPaths(model: DeclarationReflection | SomeType | undefined, prefix: string) {
  if (model instanceof DeclarationReflection) {
    for (const field of model.children ?? []) {
      if (field.isDeprecated()) continue;
      const fieldPath = prefix ? `${prefix}.${field.name}` : field.name;
      const paths = optionPaths.get(field.id) ?? new Set<string>();
      paths.add(fieldPath);
      optionPaths.set(field.id, paths);
      collectOptionPaths(field.type, fieldPath);
    }
    collectOptionPaths(model.type, prefix);
  } else if (model?.type === 'reflection') {
    collectOptionPaths(model.declaration, prefix);
  } else if (model?.type === 'reference') {
    if (model.reflection instanceof DeclarationReflection) {
      collectOptionPaths(model.reflection, prefix);
    } else if (model.name === 'Partial') {
      collectOptionPaths(model.typeArguments?.[0], prefix);
    }
  } else if (model?.type === 'array') {
    collectOptionPaths(model.elementType, `${prefix}[]`);
  } else if (model?.type === 'union' || model?.type === 'intersection') {
    for (const type of model.types) collectOptionPaths(type, prefix);
  }
}

export function load(app: Application) {
  const root = path.resolve(import.meta.dirname, '../../..');
  const pkgDir = path.join(root, 'packages/rolldown');

  const pkgJson: { exports: Record<string, { dev?: string }> } = JSON.parse(
    fs.readFileSync(path.join(pkgDir, 'package.json'), 'utf-8'),
  );
  const sourceToSubpath = Object.fromEntries(
    Object.entries(pkgJson.exports)
      .filter(([key, entry]) => entry.dev && key !== '.')
      .map(([key, entry]) => [path.resolve(pkgDir, entry.dev!), key]),
  );

  // Capture module membership before merge plugin runs
  app.converter.on(Converter.EVENT_RESOLVE_BEGIN, (context) => {
    for (const mod of context.project.children ?? []) {
      if (!mod.kindOf(ReflectionKind.Module)) continue;
      const sourcePath = mod.sources?.[0]?.fullFileName;
      if (!sourcePath) continue;
      const subpath = sourceToSubpath[path.resolve(sourcePath)];
      if (!subpath) continue;
      for (const child of mod.children ?? []) {
        symbolSubpathMap.set(child.id, `rolldown/${subpath.slice(2)}`);
      }
    }
  });

  app.converter.on(Converter.EVENT_END, ({ project }) => {
    for (const [name, prefix] of Object.entries({ InputOptions: '', OutputOptions: 'output' })) {
      const model = project.getChildByName(name);
      if (model instanceof DeclarationReflection) collectOptionPaths(model, prefix);
    }
  });

  app.renderer.defineTheme('customTheme', CustomTheme);
}

class CustomTheme extends MarkdownTheme {
  getRenderContext(page: MarkdownPageEvent<Reflection>) {
    return new CustomThemeContext(this, page, this.application.options);
  }
}

class CustomThemeContext extends MarkdownThemeContext {
  constructor(theme: MarkdownTheme, page: MarkdownPageEvent<Reflection>, options: any) {
    super(theme, page, options);
    const superPartials = this.partials;

    this.partials = {
      ...superPartials,
      // Use DefinedIn component for "Defined in: [source](link)"
      sources: (model, _options) => {
        if (!model.sources) return '';
        const sources = model.sources.map((source) => ({
          link: source.url,
          linkName: `${source.fileName}:${source.line}`,
        }));
        return `<DefinedIn :sources="${escapeAttr(JSON.stringify(sources))}" />`;
      },
      comment: (model, options) => {
        // `@kind` and `@since` are rendered by title partials instead
        const result = superPartials.comment.call(this, withoutCustomTags(model), options);
        // Remove the `**`Experimental`**` text that comes from `@experimental` tag
        return result.replace(/\*\*`Experimental`\*\*/g, '');
      },
      memberWithGroups: (model, options) => {
        const result = superPartials.memberWithGroups.call(this, model, options);
        if (model.kind === ReflectionKind.TypeAlias) return result;
        const sinceBadge = formatSinceBadge(model.comment);
        return sinceBadge ? `${sinceBadge}\n\n${result}` : result;
      },
      signatureTitle: (model, _options) => {
        const md: string[] = [];

        if (model.parent && model.parent === this.page.model) {
          // skip properties / methods
          const subpath = symbolSubpathMap.get(model.parent.id);
          if (subpath) {
            md.push(`- **Exported from**: \`${subpath}\``);
          }
        }

        const params = (model.parameters || [])
          .map((param: any) => {
            const optional = param.flags?.isOptional ? '?' : '';
            const type = this.partials.someType(param.type);
            return `\`${param.name}${optional}\`: ${type}`;
          })
          .join(', ');

        const returnType = model.type ? this.partials.someType(model.type) : '`void`';

        md.push(`- **Type**: (${params}) => ${returnType}`);

        // The comment of a hook may live on the signature or on its parent declaration.
        const kind = formatKindTag(model.comment) ?? formatKindTag(model.parent?.comment);
        if (kind) {
          md.push(`- **Kind**: ${kind}`);
        }

        if (model.comment?.modifierTags?.has('@experimental')) {
          md.push('- **Experimental**');
        }

        const sinceBadge =
          formatSinceBadge(model.comment) ?? formatSinceBadge(model.parent?.comment);
        const meta = md.join('\n');
        return sinceBadge ? `${sinceBadge}\n\n${meta}` : meta;
      },
      declarationTitle: (model) => {
        // https://github.com/typedoc2md/typedoc-plugin-markdown/blob/typedoc-plugin-markdown%404.9.0/packages/typedoc-plugin-markdown/src/theme/context/partials/member.declarationTitle.ts#L6
        const md: string[] = [];
        const paths = optionPaths.get(model.id);
        if (paths) md.push(`- **Path**: ${Array.from(paths, (path) => `\`${path}\``).join(', ')}`);

        if (model === this.page.model) {
          // skip properties
          const subpath = symbolSubpathMap.get(model.id);
          if (subpath) {
            md.push(`- **Exported from**: \`${subpath}\``);
          }
        }

        const declarationType = this.helpers.getDeclarationType(model);

        // Format type
        let typeStr: string;
        if (declarationType) {
          typeStr = this.partials.someType(declarationType);
        } else if (model.kind === ReflectionKind.TypeAlias) {
          const expandObjects = this.options.getValue('expandObjects');
          typeStr = expandObjects ? this.partials.declarationType(model) : '`object`';
        } else {
          typeStr = '`unknown`';
        }

        const type = declarationType || model.type;
        const isObjectWithChildren =
          type?.type === 'reflection' &&
          type.declaration?.children &&
          type.declaration.children.length > 0;

        if (isObjectWithChildren) {
          md.push('- **Type**: object with the properties below');
        } else {
          md.push(`- **Type**: ${typeStr}`);
        }

        const kind = formatKindTag(model.comment);
        if (kind) {
          md.push(`- **Kind**: ${kind}`);
        }

        if (model.flags?.isOptional) {
          md.push('- **Optional**');
        }

        if (
          model.defaultValue &&
          model.defaultValue !== '...' &&
          model.defaultValue !== model.name
        ) {
          md.push(`- **Default**: \`${model.defaultValue}\``);
        }

        if (model.comment?.modifierTags?.has('@experimental')) {
          md.push('- **Experimental**');
        }

        const sinceBadge = formatSinceBadge(model.comment);
        const meta = md.join('\n');
        return sinceBadge ? `${sinceBadge}\n\n${meta}` : meta;
      },
    };
  }
}

function escapeAttr(str: string) {
  return str.replace(/"/g, '&quot;');
}

const KIND_TAG = '@kind';
const SINCE_TAG = '@since';

/**
 * Formats a `@kind async parallel` tag as `` `async`, `parallel` ``.
 */
function formatKindTag(comment: Comment | undefined): string | undefined {
  const tag = comment?.getTag(KIND_TAG);
  if (!tag) return undefined;

  const kinds = tag.content
    .map((part) => part.text)
    .join('')
    .split(/[\s,]+/)
    .filter(Boolean);
  if (kinds.length === 0) return undefined;

  return kinds.map((kind) => `\`${kind}\``).join(', ');
}

const RELEASE_URL = 'https://github.com/rolldown/rolldown/releases/tag/';

/**
 * Formats a `@since` tag as a VitePress `<Badge>` component. `styles.css` styles the
 * `since-badge-*` parts, e.g.:
 * - `@since 1.3.0` -> "Added in" label + `v1.3.0` version, neutral (`type="info"`),
 *   linked to the GitHub release notes of `v1.3.0`
 * - `@since unreleased` -> "Unreleased" label only, brand color (`type="tip"`), no link
 */
function formatSinceBadge(comment: Comment | undefined): string | undefined {
  const tag = comment?.getTag(SINCE_TAG);
  if (!tag) return undefined;

  const raw = tag.content
    .map((part) => part.text)
    .join('')
    .trim()
    .replace(/^`|`$/g, '');
  if (!raw) return undefined;

  if (/^v?\d/.test(raw)) {
    const version = raw.startsWith('v') ? raw : `v${raw}`;
    const href = `${RELEASE_URL}${encodeURIComponent(version)}`;
    const title = escapeAttr(`Release notes for ${version}`);
    // The space between the spans keeps "Added in v1.3.0" readable in copied and indexed text
    return `<Badge class="since-badge" type="info"><a class="since-badge-link" href="${href}" target="_blank" rel="noreferrer" title="${title}"><span class="since-badge-label">Added in</span> <span class="since-badge-version">${escapeHtml(version)}</span></a></Badge>`;
  }

  const text = raw.toLowerCase() === 'unreleased' ? 'Unreleased' : raw;
  return `<Badge class="since-badge" type="tip"><span class="since-badge-label">${escapeHtml(text)}</span></Badge>`;
}

function escapeHtml(str: string) {
  return str.replace(/&/g, '&amp;').replace(/</g, '&lt;').replace(/>/g, '&gt;');
}

/**
 * Returns a copy of `comment` without tags rendered by custom partials (`@kind`, `@since`),
 * so that the default comment partial does not render them a second time below the title.
 */
function withoutCustomTags(comment: Comment): Comment {
  if (!comment.getTag(KIND_TAG) && !comment.getTag(SINCE_TAG)) return comment;
  const cloned = comment.clone();
  cloned.removeTags(KIND_TAG);
  cloned.removeTags(SINCE_TAG);
  return cloned;
}
