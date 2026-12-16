import { startupDirect } from 'icons/direct.js';
import { startupIndirect } from 'icons/indirect.js';

export const startupIcons = [startupDirect(), startupIndirect()];
export const loadRoute = () => import('./route.js');
export const loadDirect = () => import('icons/direct.js');
export const loadIndirect = () => import('icons/indirect.js');
