import { defineRoutes } from 'vitepress';
import {
  describeRelease,
  loadReleases,
  renderOverview,
  renderRelease,
} from '../.vitepress/changelog.ts';

const OVERVIEW = 'index';

// The overview is the `index` route here because only dynamic routes can render generated markdown.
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
        },
        content: renderOverview(releases),
      },
      ...releases.map((release, index) => ({
        params: {
          release: release.slug,
          title: `v${release.version} Release Notes`,
          description: describeRelease(release),
        },
        content: renderRelease(release, releases[index + 1]),
      })),
    ];
  },
  transformPageData(pageData) {
    const { release, title, description } = pageData.params ?? {};
    if (!release) return;
    pageData.title = title;
    pageData.description = description;
    pageData.frontmatter.description = description;
    if (release === OVERVIEW) pageData.frontmatter.outline = false;
  },
});
