import defLib from './star_local_default.cjs';
import namedLib from './star_local_named.cjs';

export default defLib;
export const api = namedLib;
export * from './star_local_default.cjs';
export * from './star_local_named.cjs';
