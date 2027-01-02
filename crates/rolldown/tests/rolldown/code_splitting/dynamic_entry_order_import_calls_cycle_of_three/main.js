const [{ c }, { a }] = await Promise.all([import('./c.js'), import('./a.js')]);

export const values = [a, c];
