import { readFileSync, readdirSync } from 'node:fs';
import path from 'node:path';
import type { DefaultTheme } from 'vitepress';

const ROOT = path.resolve(import.meta.dirname, '../..');
const REPO_URL = 'https://github.com/rolldown/rolldown';
const CHANGELOG_FILE_RE = /^CHANGELOG(?:-\d{4})?\.md$/;
const RELEASE_HEADING_RE =
  /^#{1,2} \[?v?(\d+\.\d+\.\d+(?:-[0-9A-Za-z.]+)?)\]?(?:\([^)]*\))?\s+(?:-\s+)?\(?(\d{4}-\d{2}-\d{2})\)?\s*$/;
const SECTION_HEADING_RE = /^### (.+)$/;
const ITEM_RE = /^[-*] (.+)$/;
const HEADING_RE = /^#{1,2} /;
const HTML_START_RE = /<(?!https?:\/\/[^\s<>]*>)/g;
const HIGHLIGHT_COUNT = 5;

type SectionKind = 'breaking' | 'features' | 'fixes' | 'performance' | 'contributors' | 'other';

interface ReleaseSection {
  title: string;
  kind: SectionKind;
  items: string[];
  body: string[];
}

export interface Release {
  version: string;
  slug: string;
  date: string;
  sections: ReleaseSection[];
}

const SUMMARY_LABELS: [SectionKind, string, string][] = [
  ['breaking', 'breaking change', 'breaking changes'],
  ['features', 'feature', 'features'],
  ['fixes', 'bug fix', 'bug fixes'],
  ['performance', 'performance improvement', 'performance improvements'],
  ['contributors', 'new contributor', 'new contributors'],
];

/**
 * Parses the root `CHANGELOG*.md` files into releases, newest first.
 * `CHANGELOG.md` holds the current year and `CHANGELOG-<year>.md` the archived ones.
 */
export function loadReleases(): Release[] {
  const files = readdirSync(ROOT)
    .filter((file) => CHANGELOG_FILE_RE.test(file))
    .toSorted((a, b) =>
      a === 'CHANGELOG.md' ? -1 : b === 'CHANGELOG.md' ? 1 : b.localeCompare(a),
    );
  const releases = files
    .flatMap((file) => parseChangelog(file, readFileSync(path.join(ROOT, file), 'utf-8')))
    .toSorted((a, b) => b.date.localeCompare(a.date));
  if (releases.length === 0) {
    throw new Error(`No releases found in ${files.join(', ') || 'the root CHANGELOG*.md files'}.`);
  }
  return releases;
}

function parseChangelog(file: string, source: string): Release[] {
  const releases: Release[] = [];
  let section: ReleaseSection | undefined;
  for (const [index, rawLine] of source.split('\n').entries()) {
    const release = rawLine.match(RELEASE_HEADING_RE);
    if (release) {
      const [, version, date] = release;
      releases.push({ version, slug: `v${version}`, date, sections: [] });
      section = undefined;
      continue;
    }
    if (HEADING_RE.test(rawLine)) {
      throw new Error(
        `${file}:${index + 1}: unrecognized release heading "${rawLine}". Update RELEASE_HEADING_RE in docs/.vitepress/changelog.ts.`,
      );
    }
    const line = escapeHtml(rawLine);
    const current = releases.at(-1);
    if (!current) continue;
    const heading = line.match(SECTION_HEADING_RE);
    if (heading) {
      section = { title: heading[1].trim(), kind: sectionKind(heading[1]), items: [], body: [] };
      current.sections.push(section);
      continue;
    }
    if (!section) {
      if (line.trim() === '') continue;
      section = { title: '', kind: 'other', items: [], body: [] };
      current.sections.push(section);
    }
    section.body.push(line);
    const item = line.match(ITEM_RE);
    if (item) section.items.push(item[1]);
  }
  return releases;
}

/**
 * Changelog entries are commit titles, so a `<Foo>` in one is text, not HTML.
 * Escaping it keeps markdown-it from passing it to the Vue compiler. `<https://…>` autolinks stay intact,
 * and `changelogMarkdownPlugin` restores the `<` inside code spans, which markdown-it does not unescape.
 */
function escapeHtml(line: string): string {
  return line.replace(HTML_START_RE, '&lt;');
}

function sectionKind(title: string): SectionKind {
  if (/breaking/i.test(title)) return 'breaking';
  if (/feature/i.test(title)) return 'features';
  if (/bug fix/i.test(title)) return 'fixes';
  if (/perf/i.test(title)) return 'performance';
  if (/contributor/i.test(title)) return 'contributors';
  return 'other';
}

function itemsOf(release: Release, kind: SectionKind): string[] {
  return release.sections
    .filter((section) => section.kind === kind)
    .flatMap((section) => section.items);
}

export function summarizeRelease(release: Release, separator = ' · '): string {
  const parts = SUMMARY_LABELS.flatMap(([kind, singular, plural]) => {
    const count = itemsOf(release, kind).length;
    return count === 0 ? [] : `${count} ${count === 1 ? singular : plural}`;
  });
  const others = itemsOf(release, 'other').length;
  if (others > 0) parts.push(`${others} other ${others === 1 ? 'change' : 'changes'}`);
  return parts.length > 0 ? parts.join(separator) : 'No notable changes';
}

export function describeRelease(release: Release): string {
  const date = formatDate(release.date);
  if (release.sections.length === 0) {
    return `Rolldown ${release.version} was released on ${date} with no notable changes.`;
  }
  return `Rolldown ${release.version} was released on ${date}: ${summarizeRelease(release, ', ')}.`;
}

function formatDate(date: string): string {
  return new Date(`${date}T00:00:00Z`).toLocaleDateString('en-US', {
    dateStyle: 'long',
    timeZone: 'UTC',
  });
}

function releaseLink(release: Release): string {
  return `/changelog/${release.slug}`;
}

export function renderOverview(releases: Release[]): string {
  const lines = [
    '# Changelog',
    '',
    `A summary of Rolldown releases, newest first. Open a release for its full notes, or follow along on [GitHub Releases](${REPO_URL}/releases).`,
  ];
  for (const release of releases) {
    const breaking = itemsOf(release, 'breaking').map((item) => `**Breaking:** ${item}`);
    const highlights = [
      ...breaking,
      ...itemsOf(release, 'features'),
      ...itemsOf(release, 'fixes'),
      ...itemsOf(release, 'performance'),
    ].slice(0, Math.max(HIGHLIGHT_COUNT, breaking.length));
    lines.push(
      '',
      `## [v${release.version}](${releaseLink(release)}) {#${release.slug.replaceAll('.', '-')}}`,
      '',
      `${formatDate(release.date)} · ${summarizeRelease(release)}`,
      '',
      ...highlights.map((item) => `- ${item}`),
      '',
      `[Full v${release.version} release notes →](${releaseLink(release)})`,
    );
  }
  return lines.join('\n');
}

export function renderRelease(release: Release, previous: Release | undefined): string {
  const links = [
    formatDate(release.date),
    `[GitHub release](${REPO_URL}/releases/tag/${release.slug})`,
    previous &&
      `[Compare with v${previous.version}](${REPO_URL}/compare/${previous.slug}...${release.slug})`,
  ].filter(Boolean);
  const lines = [`# Rolldown v${release.version}`, '', links.join(' · ')];
  if (release.sections.length === 0) lines.push('', 'No notable changes in this release.');
  for (const section of release.sections) {
    lines.push('');
    if (section.title) lines.push(`## ${section.title}`, '');
    lines.push(...section.body);
  }
  return lines.join('\n').trimEnd();
}

/**
 * Sitemap URLs of the changelog pages mapped to their release dates, used as their `lastmod`.
 * The pages are generated from one template file, so its git timestamp would be wrong for all of them.
 */
export function changelogLastmods(releases: Release[]): Map<string, string> {
  return new Map([
    ['changelog/', releases[0].date],
    ...releases.map((release): [string, string] => [releaseLink(release).slice(1), release.date]),
  ]);
}

export function changelogSidebar(releases: Release[]): DefaultTheme.SidebarItem[] {
  const years = Map.groupBy(releases, (release) => release.date.slice(0, 4));
  return [
    { text: 'Changelog', items: [{ text: 'All releases', link: '/changelog/' }] },
    ...[...years].map(([year, releasesInYear], index) => ({
      text: year,
      collapsed: index > 0,
      items: releasesInYear.map((release) => ({
        text: `v${release.version}`,
        link: releaseLink(release),
      })),
    })),
  ];
}
