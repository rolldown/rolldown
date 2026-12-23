const page = new URLSearchParams(location.search).get('page');
if (page === 'signup') {
  await import('./signup.js');
} else {
  await import('./sale.js');
}

document.querySelector('main').hidden = false;
for (const sheet of document.styleSheets) {
  const item = document.createElement('li');
  item.textContent = sheet.href;
  document.querySelector('ol').append(item);
}
