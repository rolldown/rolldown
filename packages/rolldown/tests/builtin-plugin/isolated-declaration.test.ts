import { isolatedDeclarationPlugin } from 'rolldown/experimental';
import { expect, test, vi } from 'vitest';

test('isolatedDeclarationPlugin shows deprecation warning', () => {
  const consoleSpy = vi.spyOn(console, 'log').mockImplementation(() => {});
  try {
    isolatedDeclarationPlugin();
    expect(consoleSpy).toHaveBeenCalledWith(
      '`isolatedDeclarationPlugin` is deprecated, please use `rolldown-plugin-dts` (https://github.com/sxzz/rolldown-plugin-dts) instead.',
    );
  } finally {
    consoleSpy.mockRestore();
  }
});
