import { extendConfig } from '@voidzero-dev/vitepress-theme/config';
import { existsSync, readFileSync } from 'node:fs';
import path from 'node:path';
import { type DefaultTheme, type HeadConfig, defineConfig } from 'vitepress';
import { groupIconMdPlugin, groupIconVitePlugin } from 'vitepress-plugin-group-icons';
import llmstxt from 'vitepress-plugin-llms';
import { addOgImage } from 'vitepress-plugin-og';
import { graphvizMarkdownPlugin } from 'vitepress-plugin-graphviz';
import { changelogLastmods, changelogSidebar, loadReleases } from './changelog.ts';
import { changelogMarkdownPlugin } from './markdown-changelog.ts';
import { createHooksGraphProcessor } from './markdown-hooks-graph.ts';

const sidebarForGuide: DefaultTheme.SidebarItem[] = [
  {
    text: 'Guide',
    items: [
      { text: 'Introduction', link: '/guide/introduction.md' },
      { text: 'Getting Started', link: '/guide/getting-started.md' },
      { text: 'Notable Features', link: '/guide/notable-features.md' },
      {
        text: 'Troubleshooting',
        link: '/guide/troubleshooting.md',
      },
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
    text: 'In-Depth',
    collapsed: true,
    items: [
      { text: 'Why Bundlers', link: '/in-depth/why-bundlers.md' },
      {
        text: 'Why Plugin Hook Filter',
        link: '/in-depth/why-plugin-hook-filter.md',
      },
      { text: 'Module Types', link: '/in-depth/module-types.md' },
      { text: 'Import Attributes', link: '/in-depth/import-attributes.md' },
      { text: 'External Modules', link: '/in-depth/external-modules.md' },
      { text: 'Directives', link: '/in-depth/directives.md' },
      { text: 'Automatic Code Splitting', link: '/in-depth/automatic-code-splitting.md' },
      { text: 'Manual Code Splitting', link: '/in-depth/manual-code-splitting.md' },
      { text: 'Inline Chunks', link: '/in-depth/inline-chunks.md' },
      { text: 'Bundling CJS', link: '/in-depth/bundling-cjs.md' },
      {
        text: 'Non ESM Output Formats',
        link: '/in-depth/non-esm-output-formats.md',
      },
      { text: 'Top Level Await', link: '/in-depth/tla-in-rolldown.md' },
      { text: 'Dead Code Elimination', link: '/in-depth/dead-code-elimination.md' },
      { text: 'Lazy Barrel Optimization', link: '/in-depth/lazy-barrel-optimization.md' },
      { text: 'Native MagicString', link: '/in-depth/native-magic-string.md' },
      { text: 'Build Report', link: '/in-depth/build-report.md' },
      { text: 'Perf Kit', link: '/in-depth/perf-kit.md' },
      { text: 'Source Phase Imports', link: '/in-depth/source-phase-imports.md' },
    ],
  },
  {
    text: 'Glossary',
    collapsed: true,
    items: [
      { text: 'Barrel Module', link: '/glossary/barrel-module.md' },
      { text: 'Entry', link: '/glossary/entry.md' },
      { text: 'Entry Chunk', link: '/glossary/entry-chunk.md' },
      { text: 'Entry Name', link: '/glossary/entry-name.md' },
      { text: 'User-defined Entry', link: '/glossary/user-defined-entry.md' },
    ],
  },
];

const sidebarForApi: DefaultTheme.SidebarItem[] = [
  {
    text: 'API',
    items: [
      { text: 'Bundler API', link: '/apis/bundler-api.md' },
      {
        text: 'Plugin API',
        link: '/apis/plugin-api.md',
        items: [
          { text: 'Hook Filters', link: '/apis/plugin-api/hook-filters.md' },
          { text: 'File URLs', link: '/apis/plugin-api/file-urls.md' },
          { text: 'Source Code Transformations', link: '/apis/plugin-api/transformations.md' },
          {
            text: 'Inter-plugin communication',
            link: '/apis/plugin-api/inter-plugin-communication.md',
          },
        ],
      },
      { text: 'Command Line Interface', link: '/apis/cli.md' },
      { text: 'Rust Crates', link: '/apis/rust-crates.md' },
    ],
  },
];

const sidebarForPlugins: DefaultTheme.SidebarItem[] = [
  {
    text: 'Built-in Plugins',
    items: [
      {
        text: 'Introduction',
        link: '/builtin-plugins/',
      },
      {
        text: 'builtin:bundle-analyzer',
        link: '/builtin-plugins/bundle-analyzer.md',
      },
      {
        text: 'builtin:esm-external-require',
        link: '/builtin-plugins/esm-external-require.md',
      },
      {
        text: 'builtin:inject',
        link: '/builtin-plugins/inject.md',
      },
      {
        text: 'builtin:replace',
        link: '/builtin-plugins/replace.md',
      },
    ],
  },
];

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

const SITE_URL = 'https://rolldown.rs';
const releases = loadReleases();

// https://vitepress.dev/reference/site-config
const config = defineConfig({
  title: 'Rolldown',
  description: 'Fast Rust-based bundler for JavaScript with Rollup-compatible API',
  lastUpdated: true,
  cleanUrls: true,
  sitemap: {
    hostname: SITE_URL,
    transformItems(items) {
      const changelogDates = changelogLastmods(releases);
      return items.map((item) => ({
        ...item,
        lastmod: changelogDates.get(item.url) ?? item.lastmod,
      }));
    },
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
        activeMatch: '/(guide|prompts|in-depth|glossary)',
        link: '/guide/getting-started.md',
      },
      { text: 'Reference', activeMatch: '/reference', link: '/reference' },
      {
        text: 'Plugins',
        activeMatch: '/builtin-plugins',
        link: '/builtin-plugins/',
      },
      {
        text: 'API',
        activeMatch: '/apis',
        link: '/apis/bundler-api.md',
      },
      { text: 'REPL', link: 'https://repl.rolldown.rs/' },
      {
        text: 'Resources',
        activeMatch: '/(team|acknowledgements|changelog|contribution-guide|development-guide)',
        items: [
          {
            text: 'Team',
            activeMatch: '/(team|acknowledgements)',
            link: '/team.md',
          },
          {
            text: 'Changelog',
            activeMatch: '/changelog',
            link: '/changelog/',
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
      // --- Guide (includes In-Depth and Glossary as collapsed sections) ---
      '/guide/': sidebarForGuide,
      '/prompts/': sidebarForGuide,
      '/in-depth/': sidebarForGuide,
      '/glossary/': sidebarForGuide,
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
      '/changelog/': changelogSidebar(releases),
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
          items: [
            { text: 'Team', link: '/team' },
            { text: 'Changelog', link: '/changelog/' },
          ],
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
        ignoreFiles: [
          'development-guide/**/*',
          'index.md',
          'README.md',
          'team.md',
          'changelog/**/*',
        ],
        description: 'Fast Rust-based bundler for JavaScript with Rollup-compatible API',
        details: '',
      }),
    ],
  },
  markdown: {
    async config(md) {
      md.use(groupIconMdPlugin);
      md.use(changelogMarkdownPlugin);
      await graphvizMarkdownPlugin(md as any, {
        processors: { 'hooks-graph': createHooksGraphProcessor() },
      });
    },
  },
  // The site-wide `og:title` and `og:url` describe the homepage, so give every other page its own.
  transformHead({ pageData, title, description }) {
    if (pageData.isNotFound || pageData.relativePath === '404.md') return;
    const pagePath = pageData.relativePath.replace(/(^|\/)index\.md$/, '$1').replace(/\.md$/, '');
    const url = new URL(pagePath, `${SITE_URL}/`).href;
    const head: HeadConfig[] = [
      ['link', { rel: 'canonical', href: url }],
      ['meta', { property: 'og:url', content: url }],
      ['meta', { property: 'og:description', content: description }],
    ];
    if (pagePath !== '') head.push(['meta', { property: 'og:title', content: title }]);
    return head;
  },
  async transformPageData(pageData, ctx) {
    // Disable "Edit this page on GitHub" for auto-generated reference docs
    if (pageData.relativePath.startsWith('reference/')) {
      pageData.frontmatter.editLink = false;
    }

    // Automatically handle OG images for all markdown files.
    if (!pageData.frontmatter.image && pageData.relativePath !== 'index.md') {
      // Dynamic routes share one template file, so name and title their images per route.
      const ogPageData = pageData.params
        ? {
            ...pageData,
            filePath: pageData.relativePath,
            title: pageData.params.title ?? pageData.title,
          }
        : pageData;
      await addOgImage(ogPageData, ctx, {
        domain: 'https://rolldown.rs',
        maxTitleSizePerLine: 16,
      });
    }
  },
});

export default extendConfig(config);
