import { extendConfig } from '@voidzero-dev/vitepress-theme/config';
import { existsSync, readFileSync } from 'node:fs';
import path from 'node:path';
import { type DefaultTheme, defineConfig } from 'vitepress';
import { groupIconMdPlugin, groupIconVitePlugin } from 'vitepress-plugin-group-icons';
import llmstxt from 'vitepress-plugin-llms';
import { addOgImage } from 'vitepress-plugin-og';
import { graphvizMarkdownPlugin } from 'vitepress-plugin-graphviz';
import { createHooksGraphProcessor } from './markdown-hooks-graph.ts';

const sidebarForGuide: DefaultTheme.SidebarItem[] = [
  {
    text: 'Start Here',
    items: [
      { text: 'Introduction', link: '/guide/introduction.md' },
      { text: 'Getting Started', link: '/guide/getting-started.md' },
      { text: 'Core Concepts', link: '/guide/core-concepts.md' },
      { text: 'Features', link: '/guide/features.md' },
      { text: 'Migrating from Rollup', link: '/guide/migrating-from-rollup.md' },
    ],
  },
  {
    text: 'Prompts',
    items: [
      {
        text: 'Configure Inline Chunks',
        link: '/prompts/inline-chunks.md',
      },
    ],
  },
  {
    text: 'Building a Bundle',
    items: [
      { text: 'Configuration', link: '/guide/configuration.md' },
      { text: 'Resolving Imports', link: '/guide/resolution.md' },
      { text: 'Source Transforms', link: '/guide/transforms.md' },
      { text: 'Assets and Module Types', link: '/in-depth/module-types.md' },
      { text: 'Import Attributes in Plugins', link: '/guide/import-attributes-in-plugins.md' },
      { text: 'Code Splitting', link: '/guide/code-splitting.md' },
      { text: 'Tree Shaking', link: '/guide/tree-shaking.md' },
      { text: 'Bundling CommonJS', link: '/in-depth/bundling-cjs.md' },
      { text: 'Directives', link: '/in-depth/directives.md' },
      { text: 'Watch Mode', link: '/guide/watch-mode.md' },
    ],
  },
  {
    text: 'Shipping a Bundle',
    items: [
      { text: 'Building a Library', link: '/guide/libraries.md' },
      { text: 'External Modules', link: '/in-depth/external-modules.md' },
      { text: 'Production Output', link: '/guide/production.md' },
      { text: 'Non-ESM Output Formats', link: '/in-depth/non-esm-output-formats.md' },
    ],
  },
  {
    text: 'Measuring and Debugging',
    items: [
      { text: 'Build Reports', link: '/in-depth/build-report.md' },
      { text: 'Measuring Startup', link: '/in-depth/perf-kit.md' },
      { text: 'Build Diagnostics', link: '/guide/diagnostics.md' },
      { text: 'Troubleshooting', link: '/guide/troubleshooting.md' },
    ],
  },
];

const sidebarForInDepth: DefaultTheme.SidebarItem[] = [
  {
    text: 'In Depth',
    items: [
      { text: 'Why Bundle JavaScript?', link: '/in-depth/why-bundlers.md' },
      { text: 'How Tree Shaking Works', link: '/in-depth/dead-code-elimination.md' },
      { text: 'How Rolldown Splits Code', link: '/in-depth/automatic-code-splitting.md' },
      { text: 'Chunk Groups', link: '/in-depth/manual-code-splitting.md' },
      { text: 'Inline Chunks', link: '/in-depth/inline-chunks.md' },
      { text: 'Lazy Barrel Modules', link: '/in-depth/lazy-barrel-optimization.md' },
      { text: 'Import Attributes', link: '/in-depth/import-attributes.md' },
      { text: 'Deferred Imports', link: '/in-depth/deferred-imports.md' },
      { text: 'Source Phase Imports', link: '/in-depth/source-phase-imports.md' },
      { text: 'Top-Level Await', link: '/in-depth/tla-in-rolldown.md' },
      { text: 'Reducing Plugin Calls', link: '/in-depth/why-plugin-hook-filter.md' },
    ],
  },
];

const nativeMagicString = '/in-depth/native-magic-string';
const sidebarForApi: DefaultTheme.SidebarItem[] = [
  {
    text: 'API',
    items: [
      { text: 'JavaScript API', link: '/apis/bundler-api.md' },
      { text: 'Command Line', link: '/apis/cli.md' },
      { text: 'In-Browser Bundling', link: '/apis/browser.md' },
      { text: 'Single-File Utilities', link: '/apis/utilities.md' },
      { text: 'Rust Crate Support', link: '/apis/rust-crates.md' },
    ],
  },
  {
    text: 'Plugin API',
    items: [
      { text: 'Writing a Plugin', link: '/apis/plugin-api.md' },
      { text: 'Hook Filters', link: '/apis/plugin-api/hook-filters.md' },
      { text: 'Emitting Files', link: '/apis/plugin-api/file-urls.md' },
      { text: 'Source Maps in Plugins', link: '/apis/plugin-api/transformations.md' },
      { text: 'Native MagicString', link: `${nativeMagicString}.md` },
      { text: 'Sharing Plugin Data', link: '/apis/plugin-api/inter-plugin-communication.md' },
    ],
  },
];

const sidebarForPlugins: DefaultTheme.SidebarItem[] = [
  {
    text: 'Plugins',
    items: [
      { text: 'Using Plugins', link: '/builtin-plugins/' },
      { text: 'Replacing Text', link: '/builtin-plugins/replace.md' },
      { text: 'Injecting Imports', link: '/builtin-plugins/inject.md' },
      { text: 'Converting External Requires', link: '/builtin-plugins/esm-external-require.md' },
      { text: 'Bundle Analysis', link: '/builtin-plugins/bundle-analyzer.md' },
    ],
  },
];

const sidebarForGlossary: DefaultTheme.SidebarItem[] = [
  {
    text: 'Glossary',
    items: [
      { text: 'All Terms', link: '/glossary/' },
      { text: 'Entry', link: '/glossary/entry.md' },
      { text: 'User-Defined Entry', link: '/glossary/user-defined-entry.md' },
      { text: 'Entry Name', link: '/glossary/entry-name.md' },
      { text: 'Entry Chunk', link: '/glossary/entry-chunk.md' },
      { text: 'Barrel Module', link: '/glossary/barrel-module.md' },
    ],
  },
];

const inDepthGuideRoutes = sidebarForGuide
  .flatMap(({ items }) => (items ?? []).map(({ link = '' }) => link.replace(/\.md$/, '')))
  .filter((route) => route.startsWith('/in-depth/'));

const importantAPIs: (string | undefined)[] = [
  '/Function.build.md',
  '/Function.rolldown.md',
  '/Function.watch.md',
  '/Interface.Plugin.md',
  '/Interface.PluginContext.md',
  '/Variable.VERSION.md',
  '/Function.defineConfig.md',
  '/Function.minify.md',
  '/Function.parse.md',
  '/Function.transform.md',
  '/Class.Visitor.md',
];

function getTypedocSidebar() {
  const filepath = path.resolve(import.meta.dirname, '../reference/typedoc-sidebar.json');
  if (!existsSync(filepath)) return [];

  try {
    return JSON.parse(readFileSync(filepath, 'utf-8')) as DefaultTheme.SidebarItem[];
  } catch (error) {
    console.error('Failed to load typedoc sidebar:', error);
    return [];
  }
}

const typedocSidebar = getTypedocSidebar().map((item) => {
  const stringifyForSort = (item: DefaultTheme.SidebarItem) =>
    (importantAPIs.includes(item.link) ? '0' : '1') + (item.text ?? '');
  return {
    ...item,
    base: '/reference',
    items: item.items
      ?.map((item) => ({
        ...item,
        text: (importantAPIs.includes(item.link) ? '★ ' : '') + item.text,
      }))
      .toSorted((a, b) => stringifyForSort(a).localeCompare(stringifyForSort(b))),
  };
});

function getOptionsSidebar() {
  const filepath = path.resolve(import.meta.dirname, '../reference/options-sidebar.json');
  if (!existsSync(filepath)) return [];

  try {
    return JSON.parse(readFileSync(filepath, 'utf-8')) as DefaultTheme.SidebarItem[];
  } catch (error) {
    console.error('Failed to load options sidebar:', error);
    return [];
  }
}

const sidebarForReference: DefaultTheme.SidebarItem[] = [
  {
    text: 'Options',
    base: '/reference',
    items: getOptionsSidebar(),
    collapsed: false,
  },
  ...typedocSidebar,
];

const sidebarForDevGuide: DefaultTheme.SidebarItem[] = [
  {
    text: 'Contribution Guide',
    items: [
      {
        text: 'Overview',
        link: '/contribution-guide/',
      },
      {
        text: 'Etiquette',
        link: 'https://developer.mozilla.org/en-US/docs/MDN/Community/Open_source_etiquette',
      },
    ],
  },
  {
    text: 'Development Guide',
    items: [
      {
        text: 'Setup the project',
        link: '/development-guide/setup-the-project.md',
      },
      {
        text: 'Building and running',
        link: '/development-guide/building-and-running.md',
      },
      { text: 'Testing', link: '/development-guide/testing.md' },
      {
        text: 'Benchmarking',
        link: '/development-guide/benchmarking.md',
      },
      {
        text: 'Tracing/Logging',
        link: '/development-guide/tracing-logging.md',
      },
      {
        text: 'Profiling',
        link: '/development-guide/profiling.md',
      },
      { text: 'Docs', link: '/development-guide/docs.md' },
      {
        text: 'Coding Style',
        link: '/development-guide/coding-style.md',
      },
    ],
  },
];

const sidebarForResources: DefaultTheme.SidebarItem[] = [
  {
    text: 'Team',
    link: '/team.md',
  },
  {
    text: 'Acknowledgements',
    link: '/acknowledgements.md',
  },
];

// https://vitepress.dev/reference/site-config
const config = defineConfig({
  title: 'Rolldown',
  description: 'Fast Rust-based bundler for JavaScript with Rollup-compatible API',
  lastUpdated: true,
  cleanUrls: true,
  sitemap: {
    hostname: 'https://rolldown.rs',
  },
  head: [
    [
      'link',
      {
        rel: 'icon',
        type: 'image/svg+xml',
        href: '/logo-without-border.svg',
      },
    ],
    ['meta', { name: 'theme-color', content: '#ff7e17' }],
    ['meta', { property: 'og:type', content: 'website' }],
    ['meta', { property: 'og:locale', content: 'en' }],
    [
      'meta',
      {
        property: 'og:title',
        content: 'Rolldown | Rust bundler for JavaScript',
      },
    ],
    [
      'meta',
      {
        property: 'og:image',
        content: 'https://rolldown.rs/og.jpg',
      },
    ],
    ['meta', { property: 'og:site_name', content: 'Rolldown' }],
    ['meta', { property: 'og:url', content: 'https://rolldown.rs/' }],
    ['meta', { name: 'twitter:card', content: 'summary_large_image' }],
    ['meta', { name: 'twitter:site', content: '@rolldown_rs' }],
  ],

  ignoreDeadLinks: true,

  themeConfig: {
    variant: 'rolldown',
    search: {
      provider: 'algolia',
      options: {
        appId: process.env.ALGOLIA_APP_ID || '',
        apiKey: process.env.ALGOLIA_API_KEY || '',
        // DocSearch 5 requires `indices`; `indexName` remains for VitePress compatibility.
        // VitePress types only declare `indexName`, so the extra field is asserted.
        indexName: 'rolldown',
        indices: ['rolldown'],
      } as DefaultTheme.AlgoliaSearchOptions & { indices: string[] },
    },

    // banner: {
    //   id: 'viteplus-alpha',
    //   text: 'Announcing Vite+ Alpha: Open source. Unified. Next-gen.',
    //   url: 'https://voidzero.dev/posts/announcing-vite-plus-alpha?utm_source=rolldown&utm_content=top_banner',
    // },

    // https://vitepress.dev/reference/default-theme-config
    nav: [
      {
        text: 'Guide',
        activeMatch: `^(?:/guide/|/glossary/|/prompts/|(?:${inDepthGuideRoutes.join('|')})(?:[./]|$))`,
        link: '/guide/introduction.md',
      },
      {
        text: 'In Depth',
        activeMatch: `^(?!(?:${[...inDepthGuideRoutes, nativeMagicString].join('|')})(?:[./]|$))/in-depth/`,
        link: '/in-depth/why-bundlers.md',
      },
      {
        text: 'API',
        activeMatch: `^(?:/apis/|${nativeMagicString}(?:[./]|$))`,
        link: '/apis/bundler-api.md',
      },
      { text: 'Reference', activeMatch: '/reference', link: '/reference' },
      { text: 'Plugins', activeMatch: '/builtin-plugins', link: '/builtin-plugins/' },
      { text: 'REPL', link: 'https://repl.rolldown.rs/' },
      {
        text: 'Resources',
        activeMatch: '/(team|acknowledgements|contribution-guide|development-guide)',
        items: [
          {
            text: 'Team',
            activeMatch: '/(team|acknowledgements)',
            link: '/team.md',
          },
          {
            text: 'Contribute',
            activeMatch: '/(contribution-guide|development-guide)',
            link: '/contribution-guide/',
          },
        ],
      },
    ],

    sidebar: {
      '/guide/': sidebarForGuide,
      '/prompts/': sidebarForGuide,
      // VitePress picks the first matching sidebar when route prefixes tie.
      ...Object.fromEntries(inDepthGuideRoutes.map((route) => [route, sidebarForGuide])),
      [nativeMagicString]: sidebarForApi,
      '/in-depth/': sidebarForInDepth,
      '/glossary/': sidebarForGlossary,
      // --- Reference (options + typedoc dictionary) ---
      '/reference/': sidebarForReference,
      // --- Plugins ---
      '/builtin-plugins/': sidebarForPlugins,
      // --- API ---
      '/apis/': sidebarForApi,
      // --- Contribute ---
      '/contribution-guide/': sidebarForDevGuide,
      '/development-guide/': sidebarForDevGuide,
      // --- Resources ---
      '/team': sidebarForResources,
      '/acknowledgements': sidebarForResources,
    },
    outline: 'deep',
    socialLinks: [
      { icon: 'x', link: 'https://twitter.com/rolldown_rs' },
      {
        icon: 'bluesky',
        link: 'https://bsky.app/profile/rolldown.rs',
      },
      { icon: 'discord', link: 'https://chat.rolldown.rs' },
      { icon: 'github', link: 'https://github.com/rolldown/rolldown' },
    ],

    footer: {
      copyright: `© 2025-present VoidZero Inc. and Rolldown contributors.`,
      nav: [
        {
          title: 'Rolldown',
          items: [
            { text: 'Guide', link: '/guide/getting-started' },
            { text: 'Reference', link: '/reference' },
            { text: 'Plugins', link: '/builtin-plugins/' },
            { text: 'API', link: '/apis/bundler-api' },
            { text: 'Contribute', link: '/contribution-guide/' },
            { text: 'REPL', link: 'https://repl.rolldown.rs/' },
          ],
        },
        {
          title: 'Resources',
          items: [{ text: 'Team', link: '/team' }],
        },
      ],
      social: [
        { icon: 'github', link: 'https://github.com/rolldown/rolldown' },
        { icon: 'discord', link: 'https://chat.rolldown.rs' },
        { icon: 'bluesky', link: 'https://bsky.app/profile/rolldown.rs' },
        { icon: 'x', link: 'https://x.com/rolldown_rs' },
      ],
    },

    editLink: {
      pattern: 'https://github.com/rolldown/rolldown/edit/main/docs/:path',
      text: 'Edit this page on GitHub',
    },
  },

  vite: {
    optimizeDeps: {
      exclude: ['@docsearch/css', 'vitepress-plugin-feedback-tracker'],
    },
    plugins: [
      groupIconVitePlugin({
        customIcon: {
          homebrew: 'logos:homebrew',
          cargo: 'vscode-icons:file-type-cargo',
        },
      }) as any,
      llmstxt({
        ignoreFiles: ['development-guide/**/*', 'index.md', 'README.md', 'team.md'],
        description: 'Fast Rust-based bundler for JavaScript with Rollup-compatible API',
        details: '',
      }),
    ],
  },
  markdown: {
    async config(md) {
      md.use(groupIconMdPlugin);
      await graphvizMarkdownPlugin(md as any, {
        processors: { 'hooks-graph': createHooksGraphProcessor() },
      });
    },
  },
  async transformPageData(pageData, ctx) {
    // Disable "Edit this page on GitHub" for auto-generated reference docs
    if (pageData.relativePath.startsWith('reference/')) {
      pageData.frontmatter.editLink = false;
    }

    // Automatically handle OG images for all markdown files.
    if (!pageData.frontmatter.image && pageData.relativePath !== 'index.md') {
      await addOgImage(pageData, ctx, {
        domain: 'https://rolldown.rs',
        maxTitleSizePerLine: 16,
      });
    }
  },
});

export default extendConfig(config);
