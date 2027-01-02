import { setMarker } from './state.js';

export async function loadHome() {
  await import('./home.js');
}

export async function loadAdmin() {
  setMarker(2);
  await import('./admin.js');
}
