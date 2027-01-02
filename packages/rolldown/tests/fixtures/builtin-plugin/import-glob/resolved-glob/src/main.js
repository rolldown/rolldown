export const file = import.meta.glob('#pages/a');
export const files = import.meta.glob(['#pages/a', '#pages/b']);
export const negated = import.meta.glob(['./pages/*.js', '!#pages/b']);
