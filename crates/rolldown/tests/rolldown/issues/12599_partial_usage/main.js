export async function loadPage(page) {
  if (page === 'home') {
    const { used } = await import('./home.js');
    return used('ok');
  }
  await import('./admin.js');
  return null;
}
