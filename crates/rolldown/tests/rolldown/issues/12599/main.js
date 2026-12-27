export async function loadPage(page) {
  if (page === 'home') {
    await import('./home.js');
  } else {
    await import('./admin.js');
  }
}
