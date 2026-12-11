import { defineRoutes } from 'vitepress';
import {
  describeRelease,
  loadReleases,
  renderOverview,
  renderRelease,
} from '../.vitepress/changelog.ts';

const OVERVIEW = 'index';

// `[release]` also renders the overview: the `index` param resolves to `changelog/index.md`, i.e. `/changelog/`.
export default defineRoutes({
  watch: ['../../CHANGELOG*.md'],
  paths() {
    const releases = loadReleases();
    return [
      {
        params: {
          release: OVERVIEW,
          title: 'Changelog',
          description:
            'Rolldown release notes, including new features, bug fixes, performance improvements, and breaking changes.',
          date: releases[0].date,
        },
        content: renderOverview(releases),
      },
      ...releases.map((release, index) => ({
        params: {
          release: release.slug,
          title: `v${release.version} Release Notes`,
          description: describeRelease(release),
          date: release.date,
        },
        content: renderRelease(release, releases[index + 1]),
      })),
    ];
  },
  transformPageData(pageData) {
    const { release, title, description, date } = pageData.params ?? {};
    if (!release) return;
    pageData.title = title;
    pageData.description = description;
    pageData.frontmatter.description = description;
    pageData.lastUpdated = Date.parse(`${date}T00:00:00Z`);
    if (release === OVERVIEW) pageData.frontmatter.outline = false;
  },
});
