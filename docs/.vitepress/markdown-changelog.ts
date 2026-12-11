import type { MarkdownRenderer } from 'vitepress';

type Token = ReturnType<MarkdownRenderer['parse']>[number];
type TokenConstructor = new (type: string, tag: string, nesting: Token['nesting']) => Token;

const REPO_URL = 'https://github.com/rolldown/rolldown';
const USER_URLS: Record<string, string> = {
  Copilot: 'https://github.com/apps/copilot-swe-agent',
};
const REFERENCE_RE =
  /(?<![\w&/])#(\d+)(?!\w)|(?<=\bby )@([A-Za-z\d-]+)(\[bot\])?(?![\w/-])|^@([A-Za-z\d-]+)(?= made their first contribution)/g;

/**
 * The `changelog/` pages render entries of the root `CHANGELOG*.md` files, which are written for GitHub.
 * This rule links their bare `#123` references and `by @user` credits, which GitHub autolinks but VitePress does not.
 * It also restores the `<` that `escapeHtml` in `changelog.ts` escaped inside code, where markdown-it renders text verbatim.
 */
export function changelogMarkdownPlugin(md: MarkdownRenderer): void {
  md.core.ruler.after('text_join', 'rolldown-changelog', (state) => {
    if (!state.env.relativePath?.startsWith('changelog/')) return;

    for (const token of state.tokens) {
      if (token.type === 'fence' || token.type === 'code_block') {
        token.content = unescapeLessThan(token.content);
      }
      if (token.type === 'inline' && token.children) {
        for (const child of token.children) {
          if (child.type === 'code_inline') child.content = unescapeLessThan(child.content);
        }
        token.children = linkReferences(token.children, state.Token);
      }
    }
  });
}

function unescapeLessThan(content: string): string {
  return content.replaceAll('&lt;', '<');
}

function linkReferences(children: Token[], TokenClass: TokenConstructor): Token[] {
  const result: Token[] = [];
  let linkDepth = 0;
  for (const child of children) {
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
          : (USER_URLS[user ?? contributor] ?? `https://github.com/${user ?? contributor}`);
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
