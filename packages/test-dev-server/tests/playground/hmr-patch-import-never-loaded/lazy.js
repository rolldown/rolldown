// Counts its runs, so the spec can check that nothing loaded it before the edit.
window.__lazyRuns = (window.__lazyRuns ?? 0) + 1;

export const value = 'lazy';
