import './peer.js';
import source wasm from './add.wasm';

export function expected() {
  return wasm;
}
export function load() {
  return import.source('./add.wasm');
}
