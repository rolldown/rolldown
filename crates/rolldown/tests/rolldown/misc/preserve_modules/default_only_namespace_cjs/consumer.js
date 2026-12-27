import * as hello from './hello.js';

export const getStatic = () => hello;
export const getDynamic = () => import('./hello.js');
