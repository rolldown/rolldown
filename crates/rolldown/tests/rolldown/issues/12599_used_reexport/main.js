export async function loadPage(page) {
  if (page === 'home') {
    const { format } = await import('./home.js');
    return format('hi');
  }
  await import('./admin.js');
  return null;
}
