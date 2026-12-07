log.push('cloudflare start');
await new Promise((r) => setTimeout(r, 1));
log.push('cloudflare end');
export default { name: 'cloudflare' };
