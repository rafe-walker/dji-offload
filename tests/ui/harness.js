'use strict';
// Loads one of the app's pages in jsdom the way src/gui/mod.rs does: the
// /*CSS*/, /*BRAND*/ and /*UIJS*/ placeholders are filled in, `window.ipc` is a
// stub that records what the page posts back to Rust, and messages are fed in
// through the same `dj.init` / `dj.recv` entry points Rust calls.

const fs = require('node:fs');
const path = require('node:path');
const { JSDOM, VirtualConsole } = require('jsdom');

const UI = path.join(__dirname, '..', '..', 'assets', 'ui');
const read = (f) => fs.readFileSync(path.join(UI, f), 'utf8');

// Same substitutions as `page()` in src/gui/mod.rs (brand colours omitted).
function template(file, subst = {}) {
  const fill = (s, key, val) => s.split(key).join(val);
  let html = read(file);
  html = fill(html, '/*CSS*/', read('ui.css'));
  html = fill(html, '/*BRAND*/', '');
  html = fill(html, '/*UIJS*/', read('ui.js'));
  for (const [k, v] of Object.entries(subst)) html = fill(html, k, v);
  return html;
}

// Open a page. Returns { win, dj, doc, posted, errors, flush, text }.
function open(file, { width = 900, height = 640, subst } = {}) {
  const posted = [];
  const errors = [];
  const vc = new VirtualConsole();
  vc.on('jsdomError', (e) => errors.push(e));
  vc.on('error', (e) => errors.push(e));
  const dom = new JSDOM(template(file, subst), {
    runScripts: 'dangerously',
    pretendToBeVisual: true,
    virtualConsole: vc,
    url: 'https://app.invalid/',
    beforeParse(win) {
      win.ipc = { postMessage: (s) => posted.push(JSON.parse(s)) };
      // jsdom does no layout: give the map a size so it can place dots.
      Object.defineProperty(win.HTMLElement.prototype, 'clientWidth', { configurable: true, get: () => width });
      Object.defineProperty(win.HTMLElement.prototype, 'clientHeight', { configurable: true, get: () => height });
    },
  });
  const win = dom.window;
  const doc = win.document;
  // Wait for the page's requestAnimationFrame-batched render.
  const flush = () => new Promise((res) => win.requestAnimationFrame(() => win.requestAnimationFrame(() => res())));
  return {
    dom, win, doc, posted, errors, flush,
    dj: (() => { try { return win.eval('dj'); } catch { return null; } })(),
    $: (sel) => doc.querySelector(sel),
    $$: (sel) => [...doc.querySelectorAll(sel)],
    text: (sel) => (doc.querySelector(sel) ? doc.querySelector(sel).textContent : ''),
    close: () => win.close(),
  };
}

// Feed messages the way Rust does and wait for the render.
async function feed(page, msgs) {
  page.dj.recv(msgs);
  await page.flush();
}

// Start a page as Rust does after the `ready` message: init with a (possibly
// empty) history.
async function start(file, history = [], opts) {
  const page = open(file, opts);
  if (page.dj) page.dj.init({ brand: 'Example' }, history);
  await page.flush();
  return page;
}

module.exports = { open, feed, start, template, read, UI };
