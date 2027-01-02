#!/usr/bin/env node
// Serves stoke-website/dist/, runs the 13-viewport Playwright site check against scripts/site.json,
// and optionally saves 1440x900 visual preview screenshots.
//
// Usage:
//   node docs/skills/stoke-docs/scripts/verify_site.mjs [path-to-stoke-website]
//     [--only /docs/forms/,/changelog/]
//     [--preview /docs/forms/,/changelog/]
//     [--preview-dir /tmp/stoke-site-previews]
//     [--port 8792]
import { spawn } from 'node:child_process';
import fs from 'node:fs';
import path from 'node:path';
import { fileURLToPath, pathToFileURL } from 'node:url';

const SCRIPT_DIR = path.dirname(fileURLToPath(import.meta.url));
const REPO_ROOT = path.resolve(SCRIPT_DIR, '../../../..');

const rawArgs = process.argv.slice(2);
let siteRootArg = '../stoke-website';
let onlyUrls = null;
let previewUrls = [];
let previewDir = '/tmp/stoke-site-previews';
let port = '8792';

for (let i = 0; i < rawArgs.length; i++) {
  const a = rawArgs[i];
  if (a === '--only' && rawArgs[i + 1]) {
    onlyUrls = new Set(rawArgs[++i].split(',').filter(Boolean));
  } else if (a === '--preview' && rawArgs[i + 1]) {
    previewUrls = rawArgs[++i].split(',').filter(Boolean);
  } else if (a === '--preview-dir' && rawArgs[i + 1]) {
    previewDir = rawArgs[++i];
  } else if (a === '--port' && rawArgs[i + 1]) {
    port = rawArgs[++i];
  } else if (!a.startsWith('--')) {
    siteRootArg = a;
  }
}

const SITE_ROOT = path.resolve(siteRootArg);
const DIST = path.join(SITE_ROOT, 'dist');
const SITE_JSON = path.join(SITE_ROOT, 'scripts/site.json');
const SERVE_DIST = path.join(SITE_ROOT, 'scripts/serve-dist.mjs');
const BASE = `http://127.0.0.1:${port}`;
const WIDTHS = [1920, 1440, 1320, 1280, 1180, 1100, 1001, 1000, 820, 641, 640, 390, 360];

async function loadPlaywright() {
  const candidates = [
    path.join(SITE_ROOT, 'node_modules/playwright/index.mjs'),
    path.join(REPO_ROOT, 'node_modules/playwright/index.mjs'),
  ];
  for (const c of candidates) {
    if (fs.existsSync(c)) {
      return import(pathToFileURL(c).href);
    }
  }
  return import('playwright');
}

const { chromium } = await loadPlaywright();
const SITE = JSON.parse(fs.readFileSync(SITE_JSON, 'utf8'));

const server = spawn(process.execPath, [SERVE_DIST, DIST, port], {
  stdio: ['ignore', 'pipe', 'pipe'],
});

async function waitUp() {
  for (let i = 0; i < 40; i++) {
    try {
      const r = await fetch(`${BASE}/`);
      if (r.ok) return;
    } catch {}
    await new Promise((r) => setTimeout(r, 150));
  }
  throw new Error(`serve-dist did not come up on ${BASE}`);
}

let browser;
try {
  await waitUp();
  try {
    browser = await chromium.launch({ headless: true });
  } catch {
    browser = await chromium.launch({ headless: true, channel: 'chrome' });
  }

  const ctx = await browser.newContext();
  let bad = 0;
  const fail = (...args) => {
    bad++;
    console.log('FAIL', ...args);
  };

  const seen = new Map();
  async function fetchPage(u) {
    if (seen.has(u)) return seen.get(u);
    const m = await fetch(BASE + u, { redirect: 'manual' });
    const r = m.status >= 300 && m.status < 400 ? await fetch(BASE + u, { redirect: 'follow' }) : m;
    const t = r.ok ? await r.text() : null;
    seen.set(u, { status: m.status, html: t, to: m.headers.get('location') });
    return seen.get(u);
  }

  async function check(pg) {
    const want = pg.url === '/404.html' ? 404 : 200;
    const u = pg.url === '/404.html' ? '/this-page-does-not-exist/' : pg.url;
    const r = await fetch(BASE + u, { redirect: 'manual' });
    if (r.status !== want && !(want === 200 && [301, 308].includes(r.status))) {
      fail(pg.url, 'status', r.status, 'want', want);
    }
    if (want === 200 && [301, 308].includes(r.status)) {
      fail(pg.url, 'redirects to', r.headers.get('location'), '- link to the final URL instead');
    }

    const page = await ctx.newPage();
    page.on('pageerror', (e) => fail(pg.url, 'js error', e.message));

    for (const w of WIDTHS) {
      await page.setViewportSize({ width: w, height: 900 });
      await page.goto(BASE + u, { waitUntil: 'networkidle' });
      await page.evaluate(() => document.fonts.ready);
      const x = await page.evaluate(() => ({
        side: document.documentElement.scrollWidth > innerWidth,
        img: [...document.images].filter((i) => !i.complete || !i.naturalWidth).map((i) => i.src),
        html: document.documentElement.outerHTML,
        links: [...document.querySelectorAll('a[href]')].map((a) => a.getAttribute('href')),
        canon: document.querySelector('link[rel=canonical]')?.href || null,
        title: document.title,
        desc: document.querySelector('meta[name=description]')?.content || null,
      }));

      if (x.side) fail(pg.url, w, 'scrolls sideways');
      for (const img of x.img) fail(pg.url, w, 'broken image', img);
      if (/\{\{|\{%|\[\[HOLE|<sc-(if|for)|onClick="\{\{/.test(x.html)) {
        fail(pg.url, w, 'template syntax left in the page');
      }
      if (/stoke\.example|\.dc\.html|_blob\//.test(x.html)) {
        fail(pg.url, w, 'design-only address left in the page');
      }
      if (w === 1440 && pg.url !== '/404.html') {
        if (!x.canon) {
          fail(pg.url, 'no canonical');
        } else {
          const c = new URL(x.canon);
          if (c.origin !== SITE.base_url || c.pathname !== pg.url) {
            fail(pg.url, 'canonical is', x.canon, 'want', SITE.base_url + pg.url);
          }
        }
        if (x.title !== pg.title_tag) {
          fail(pg.url, 'title is', JSON.stringify(x.title), 'want', JSON.stringify(pg.title_tag));
        }
        if (x.desc !== pg.description) {
          fail(pg.url, 'description differs from site.json');
        }
      }
      if (w === 1440) {
        for (const l of new Set(x.links)) {
          if (/^(https?:|mailto:)/.test(l)) continue;
          const [file, hash] = l.split('#');
          const target = file === '' ? u : new URL(file, BASE + u).pathname;
          if (['#github', '#license', ''].includes(l)) {
            fail(pg.url, 'placeholder link', l);
            continue;
          }
          const t = await fetchPage(target);
          if (!t.html) {
            fail(pg.url, 'dead link', l, t.status);
            continue;
          }
          if (t.status >= 300) {
            fail(pg.url, 'link redirects', l, '->', t.to, '(link to the final URL; usually the trailing slash)');
          }
          if (hash && hash !== 'top' && !t.html.includes(`id="${hash}"`)) {
            fail(pg.url, 'missing anchor', l);
          }
        }
      }
    }
    await page.close();
    console.log('checked', pg.url);
  }

  const queue = SITE.pages.filter((p) => !onlyUrls || onlyUrls.has(p.url));
  await Promise.all(
    Array.from({ length: 4 }, async () => {
      while (queue.length) await check(queue.shift());
    })
  );

  if (previewUrls.length > 0) {
    fs.mkdirSync(previewDir, { recursive: true });
    const page = await browser.newPage({ viewport: { width: 1440, height: 900 }, deviceScaleFactor: 1 });
    for (const u of previewUrls) {
      const slug = u.replace(/^\/|\/$/g, '').replace(/\//g, '-') || 'home';
      const out = path.join(previewDir, `preview-${slug}.png`);
      const resp = await page.goto(BASE + u, { waitUntil: 'networkidle' });
      if (!resp || resp.status() !== 200) {
        fail(u, 'preview status', resp ? resp.status() : 'no response');
      }
      await page.evaluate(() => document.fonts.ready);
      await page.screenshot({ path: out });
      console.log('preview saved', out);
    }
    await page.close();
  }

  console.log(bad ? `${bad} problem(s)` : 'all clear');
  process.exitCode = bad ? 1 : 0;
} finally {
  if (browser) await browser.close();
  server.kill('SIGTERM');
}
