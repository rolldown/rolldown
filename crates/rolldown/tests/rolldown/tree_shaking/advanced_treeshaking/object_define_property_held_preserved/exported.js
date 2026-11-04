export const exported = {};
Object.defineProperty(exported, 'x', { value: 'LIVE_export_declaration' });
Object.defineProperty(exported, 'y', { value: 1 });

const byName = {};
Object.defineProperty(byName, 'x', { value: 'LIVE_export_specifier' });
Object.defineProperty(byName, 'y', { value: 1 });
export { byName as exportedByName };
