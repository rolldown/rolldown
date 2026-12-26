export const load = async () => {
  const { later } = await import('./z.js');
  return later();
};
