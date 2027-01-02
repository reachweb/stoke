#!/usr/bin/env node
// Syncs stoke-website/scripts/site.json (pages, docs_menu, search_index) from a fresh dist/ export.
// Usage: node docs/skills/stoke-docs/scripts/sync_site_json.mjs [path-to-stoke-website]
import fs from 'node:fs';
import path from 'node:path';

const SITE_ROOT = path.resolve(process.argv[2] || '../stoke-website');
const DIST = path.join(SITE_ROOT, 'dist');
const SITE_JSON_PATH = path.join(SITE_ROOT, 'scripts/site.json');

if (!fs.existsSync(DIST)) {
  console.error(`dist/ not found at ${DIST} — run "stoke build --static --clean --out dist --base-url https://stoke.rs" first.`);
  process.exit(2);
}

const existing = JSON.parse(fs.readFileSync(SITE_JSON_PATH, 'utf8'));

function decodeHtml(s) {
  return s
    .replace(/&#x2f;/gi, '/')
    .replace(/&#42;/g, '*')
    .replace(/&#95;/g, '_')
    .replace(/&amp;/g, '&')
    .replace(/&lt;/g, '<')
    .replace(/&gt;/g, '>')
    .replace(/&quot;/g, '"')
    .replace(/&#x27;|&#39;|&apos;/g, "'")
    .replace(/&nbsp;/g, '\u00a0');
}

function readHtmlMeta(relHtml) {
  const html = fs.readFileSync(path.join(DIST, relHtml), 'utf8');
  const titleMatch = html.match(/<title>([^<]+)<\/title>/);
  const descMatch = html.match(/<meta\s+name="description"\s+content="([^"]*)"/);
  const h1Match = html.match(/<h1[^>]*>([\s\S]*?)<\/h1>/);
  return {
    html,
    title_tag: titleMatch ? decodeHtml(titleMatch[1].trim()) : '',
    description: descMatch ? decodeHtml(descMatch[1].trim()) : '',
    h1: h1Match ? decodeHtml(h1Match[1].replace(/<[^>]+>/g, '').trim()) : '',
  };
}

const qs = readHtmlMeta('docs/quickstart/index.html');
const searchMatch = qs.html.match(/<script type="application\/json" id="search-index">([\s\S]*?)<\/script>/);
if (!searchMatch) throw new Error('Could not find #search-index in docs/quickstart/index.html');
const search_index = JSON.parse(searchMatch[1]);

const navMatch = qs.html.match(/<nav class="side"[^>]*>([\s\S]*?)<\/nav>/);
if (!navMatch) throw new Error('Could not find <nav class="side"> in docs/quickstart/index.html');
const navHtml = navMatch[1];

const designByUrl = new Map(existing.pages.map((p) => [p.url, p.design ?? null]));

const docs_menu = [];
const docUrlsOrdered = [];
const groupRe = /<button[^>]*id="g-([^"]+)"[^>]*>([\s\S]*?)<svg[\s\S]*?<\/button>\s*<ul[^>]*>([\s\S]*?)<\/ul>/g;
let gm;
while ((gm = groupRe.exec(navHtml)) !== null) {
  const label = decodeHtml(gm[2].replace(/<[^>]+>/g, '').trim());
  const listHtml = gm[3];
  const pages = [];
  const linkRe = /<li><a href="([^"]+)"[^>]*>([\s\S]*?)<\/a><\/li>/g;
  let lm;
  while ((lm = linkRe.exec(listHtml)) !== null) {
    const url = decodeHtml(lm[1]);
    const title = decodeHtml(lm[2].replace(/<[^>]+>/g, '').trim());
    docUrlsOrdered.push(url);
    const rel = url.replace(/^\//, '') + 'index.html';
    const meta = readHtmlMeta(rel);
    const tocMatch = meta.html.match(/<aside class="toc"[^>]*>[\s\S]*?<ul>([\s\S]*?)<\/ul>/);
    const sections = [];
    if (tocMatch) {
      const tocRe = /<li><a href="#([^"]+)">([\s\S]*?)<\/a><\/li>/g;
      let tm;
      while ((tm = tocRe.exec(tocMatch[1])) !== null) {
        sections.push({
          id: tm[1],
          title: decodeHtml(tm[2].replace(/<[^>]+>/g, '').trim()),
        });
      }
    }
    pages.push({
      title,
      url,
      written: true,
      design: designByUrl.get(url) ?? null,
      sections,
    });
  }
  docs_menu.push({ group: label, pages });
}

const homeMeta = readHtmlMeta('index.html');
const changelogMeta = readHtmlMeta('changelog/index.html');
const notFoundMeta = readHtmlMeta('404.html');

const pages = [
  {
    title: 'Home',
    url: '/',
    design: designByUrl.get('/') ?? 'pages/Home.html',
    title_tag: homeMeta.title_tag,
    description: homeMeta.description,
  },
  ...docUrlsOrdered.map((url) => {
    const rel = url.replace(/^\//, '') + 'index.html';
    const m = readHtmlMeta(rel);
    return {
      title: m.h1,
      url,
      design: designByUrl.get(url) ?? null,
      title_tag: m.title_tag,
      description: m.description,
    };
  }),
  {
    title: 'Changelog',
    url: '/changelog/',
    design: designByUrl.get('/changelog/') ?? 'pages/Changelog.html',
    title_tag: changelogMeta.title_tag,
    description: changelogMeta.description,
  },
  {
    title: 'Page not found',
    url: '/404.html',
    design: designByUrl.get('/404.html') ?? 'pages/NotFound.html',
    title_tag: notFoundMeta.title_tag,
    description: notFoundMeta.description,
  },
];

const nextSite = {
  base_url: existing.base_url,
  pages,
  docs_menu,
  fieldtypes: existing.fieldtypes,
  search_index,
  design_links: existing.design_links,
};

fs.writeFileSync(SITE_JSON_PATH, JSON.stringify(nextSite, null, 2) + '\n', 'utf8');
console.log(
  `Synced ${SITE_JSON_PATH}: ${pages.length} pages, ${docs_menu.length} groups (${docUrlsOrdered.length} docs), ${search_index.length} search rows.`
);
