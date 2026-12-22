import * as specifiers from './specifiers.js';

export const loadMember = () => import(/* @vite-ignore */ specifiers.url);
export const loadOptional = () => import(/* @vite-ignore */ specifiers?.url);
export const loadMeta = () => import(/* @vite-ignore */ import.meta.url);
