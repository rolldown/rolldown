// node smoke.mjs DIST BASE_PREFIX [path]
// Serves DIST under BASE_PREFIX (decoded, e.g. "/{{BASE_PATH}}/" or "/static/"), opens index.html
// in Chromium, waits for network idle, and prints uncaught page errors, JS load failures, JS chunks
// fetched, and the first bit of rendered body text. Non-asset requests get 404 (no backend).
import http from 'node:http';
import fs from 'node:fs';
import path from 'node:path';
import { createRequire } from 'node:module';
const { chromium } = createRequire(import.meta.url)('playwright');

const [DIST, PREFIX, PAGE = '/'] = process.argv.slice(2);
const types = {
  '.js': 'text/javascript',
  '.css': 'text/css',
  '.html': 'text/html',
  '.json': 'application/json',
  '.svg': 'image/svg+xml',
  '.wasm': 'application/wasm',
  '.png': 'image/png',
  '.woff2': 'font/woff2',
};
const server = http.createServer((req, res) => {
  let p = decodeURIComponent(req.url.split('?')[0]);
  let file = null;
  if (p.startsWith(PREFIX)) file = path.join(DIST, p.slice(PREFIX.length));
  else if (!path.extname(p)) file = path.join(DIST, 'index.html');
  if (file && fs.existsSync(file) && fs.statSync(file).isFile()) {
    res.writeHead(200, { 'content-type': types[path.extname(file)] ?? 'application/octet-stream' });
    fs.createReadStream(file).pipe(res);
  } else {
    res.writeHead(404);
    res.end();
  }
});
await new Promise((r) => server.listen(0, r));
const port = server.address().port;
const browser = await chromium.launch();
const page = await browser.newPage();
const errors = [],
  jsFail = [],
  js = new Set();
page.on('pageerror', (e) => errors.push(String(e.message).slice(0, 200)));
page.on('response', (r) => {
  if (r.url().endsWith('.js')) {
    if (r.status() !== 200) jsFail.push(r.url());
    else js.add(r.url().replace(/[.-][A-Za-z0-9_-]{8}\.js$/, '.js'));
  }
});
await page.goto(`http://localhost:${port}${PAGE}`, { waitUntil: 'load' });
await page.waitForLoadState('networkidle', { timeout: 15000 }).catch(() => {});
await page.waitForTimeout(3000);
const text = (await page.evaluate(() => document.body?.innerText ?? ''))
  .replace(/\s+/g, ' ')
  .slice(0, 160);
console.log(JSON.stringify({ errors, jsFail, jsLoaded: js.size, text }));
await browser.close();
server.close();
