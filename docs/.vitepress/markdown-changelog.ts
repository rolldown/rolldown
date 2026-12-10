import type { MarkdownRenderer } from 'vitepress';

type Token = ReturnType<MarkdownRenderer['parse']>[number];
type TokenConstructor = new (type: string, tag: string, nesting: Token['nesting']) => Token;

const REPO_URL = 'https://github.com/rolldown/rolldown';
const REFERENCE_RE =
  /(?<![\w&/])#(\d+)(?!\w)|(?<=\bby )@([A-Za-z\d-]+)(\[bot\])?(?![\w/-])|^@([A-Za-z\d-]+)(?= made their first contribution)/g;

/**
 * The `changelog/` pages render entries of the root `CHANGELOG*.md` files, which are written for GitHub.
 * This rule adapts them to the docs:
 * - links bare `#123` references and `by @user` credits, which GitHub autolinks but VitePress does not
 * - renders inline HTML as text, because commit titles such as `From<String>` are not HTML and break the Vue compiler
 */
export function changelogMarkdownPlugin(md: MarkdownRenderer): void {
  md.core.ruler.after('text_join', 'rolldown-changelog', (state) => {
    if (!state.env.relativePath?.startsWith('changelog/')) return;

    for (const token of state.tokens) {
      if (token.type === 'inline' && token.children) {
        token.children = linkReferences(token.children, state.Token);
      }
    }
  });
}

function linkReferences(children: Token[], TokenClass: TokenConstructor): Token[] {
  const result: Token[] = [];
  let linkDepth = 0;
  for (const child of children) {
    if (child.type === 'html_inline') child.type = 'text';
    if (child.type === 'link_open') linkDepth++;
    if (child.type === 'link_close') linkDepth--;
    if (child.type !== 'text' || linkDepth > 0) {
      result.push(child);
      continue;
    }

    let lastIndex = 0;
    for (const match of child.content.matchAll(REFERENCE_RE)) {
      const [text, pr, user, bot, contributor] = match;
      const href = pr
        ? `${REPO_URL}/pull/${pr}`
        : bot
          ? `https://github.com/apps/${user}`
          : `https://github.com/${user ?? contributor}`;
      result.push(textToken(child.content.slice(lastIndex, match.index), child, TokenClass));
      const open = new TokenClass('link_open', 'a', 1);
      open.attrs = [['href', href]];
      result.push(open, textToken(text, child, TokenClass), new TokenClass('link_close', 'a', -1));
      lastIndex = match.index + text.length;
    }
    if (lastIndex === 0) {
      result.push(child);
    } else {
      result.push(textToken(child.content.slice(lastIndex), child, TokenClass));
    }
  }
  return result.filter((token) => token.type !== 'text' || token.content !== '');
}

function textToken(content: string, source: Token, TokenClass: TokenConstructor): Token {
  const token = new TokenClass('text', '', 0);
  token.content = content;
  token.level = source.level;
  return token;
}
