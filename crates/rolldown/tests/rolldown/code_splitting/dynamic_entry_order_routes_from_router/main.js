const { server_exports } = await import('./server.js');
const r = await server_exports.default();
if (!(r.join() === '1:router(ctx),2:router(ctx)')) throw new Error('bad ' + r);
