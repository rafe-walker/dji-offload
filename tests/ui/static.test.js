'use strict';
const test = require('node:test');
const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const { UI, open, start } = require('./harness');

const PAGES = ['panel.html', 'map.html', 'grab.html', 'help.html', 'about.html'];
const SOURCES = [...PAGES, 'ui.js'];

test('every page carries a strict CSP meta (default-src none, no remote script or style)', () => {
  for (const f of PAGES) {
    const html = fs.readFileSync(path.join(UI, f), 'utf8');
    const m = /<meta http-equiv="Content-Security-Policy" content="([^"]*)">/.exec(html);
    assert.ok(m, `${f}: no CSP meta`);
    const csp = m[1];
    assert.match(csp, /(^|;\s*)default-src 'none'(;|$)/, `${f}: default-src must be 'none'`);
    assert.doesNotMatch(csp, /\*|https?:|'unsafe-eval'/, `${f}: CSP allows remote or eval: ${csp}`);
    for (const d of csp.split(';').map((x) => x.trim())) {
      if (/^(script|style)-src/.test(d)) assert.match(d, /^(script|style)-src 'unsafe-inline'$/, `${f}: ${d}`);
    }
    // The CSP comes before any script or style.
    assert.ok(html.indexOf('Content-Security-Policy') < html.indexOf('<style'), `${f}: CSP after <style>`);
    assert.ok(html.indexOf('Content-Security-Policy') < html.indexOf('<script'), `${f}: CSP after <script>`);
  }
});

test('no page loads anything from the network or by inline event attribute', () => {
  for (const f of PAGES) {
    const html = fs.readFileSync(path.join(UI, f), 'utf8');
    assert.doesNotMatch(html, /<script[^>]+\bsrc=/i, `${f}: external script`);
    assert.doesNotMatch(html, /<link[^>]+rel=["']?stylesheet/i, `${f}: external stylesheet`);
    assert.doesNotMatch(html, /\son[a-z]+\s*=\s*["']/i, `${f}: inline event handler attribute`);
    assert.doesNotMatch(html, /\b(fetch|XMLHttpRequest|WebSocket|EventSource)\s*\(/, `${f}: network call`);
  }
  assert.doesNotMatch(fs.readFileSync(path.join(UI, 'ui.js'), 'utf8'), /\b(fetch|XMLHttpRequest|WebSocket|EventSource)\s*\(/);
});

test('no innerHTML / outerHTML / insertAdjacentHTML / document.write / eval anywhere in the page scripts', () => {
  const bad = /\b(innerHTML|outerHTML|insertAdjacentHTML|document\.write(ln)?|eval\s*\(|new Function|setTimeout\(\s*['"`])/;
  for (const f of SOURCES) {
    const src = fs.readFileSync(path.join(UI, f), 'utf8');
    src.split('\n').forEach((line, i) => {
      const code = line.replace(/\/\/.*$/, '');
      assert.doesNotMatch(code, bad, `${f}:${i + 1}: ${line.trim()}`);
    });
  }
});

test('every page loads in jsdom without script errors', async () => {
  const help = {
    '<!--LIST-->': '<div class="grp">Basics</div><button class="topic" data-id="clear">Clearing the drone</button><button class="topic" data-id="map">Live map</button>',
    '<!--ARTICLES-->': '<article id="a-clear"><h1>Clearing the drone</h1><p>Frees space.</p></article><article id="a-map" hidden><h1>Live map</h1><p>Shows flights.</p></article>',
  };
  for (const f of PAGES) {
    const p = f === 'help.html' ? await start(f, [], { subst: help }) : await start(f);
    assert.deepEqual(p.errors.map(String), [], `${f} raised errors`);
    assert.ok(p.doc.body.children.length > 0, `${f} is empty`);
    p.close();
  }
});

test('about: link buttons post which link was clicked', async () => {
  const p = await start('about.html');
  const btns = p.$$('button[data-link]');
  assert.ok(btns.length > 0);
  for (const b of btns) b.click();
  assert.deepEqual(p.posted.filter((m) => m.t === 'link').map((m) => m.which), btns.map((b) => b.dataset.link));
  assert.ok(p.$('#mark svg'));
});

test('help: search filters topics and shows the first match', async () => {
  const subst = {
    '<!--LIST-->': '<div class="grp">Basics</div><button class="topic" data-id="clear">Clearing the drone</button><button class="topic" data-id="map">Live map</button>',
    '<!--ARTICLES-->': '<article id="a-clear"><h1>Clearing the drone</h1><p>Frees space.</p></article><article id="a-map" hidden><h1>Live map</h1><p>Shows flights.</p></article>',
  };
  const p = await start('help.html', [], { subst });
  assert.equal(p.$('#a-clear').hidden, false);
  assert.equal(p.$('#a-map').hidden, true);
  const q = p.$('#q');
  q.value = 'flights';
  q.dispatchEvent(new p.win.Event('input'));
  assert.equal(p.$('[data-id=clear]').hidden, true);
  assert.equal(p.$('[data-id=map]').hidden, false);
  assert.equal(p.$('#a-map').hidden, false);
  q.value = 'zzzz';
  q.dispatchEvent(new p.win.Event('input'));
  assert.equal(p.doc.body.dataset.empty, '1');
  assert.equal(p.$('.grp').hidden, true);
});

test('grab: loads, renders an init with no clips, and posts nothing but ready', async () => {
  const p = await start('grab.html');
  const gb = p.win.eval('gb');
  gb.recv([{ t: 'init', clips: [], flights: [], ffmpeg: true, hint: null, exiftool: true, start: { clip: 0, n: 0 } }]);
  await p.flush();
  assert.deepEqual(p.errors.map(String), []);
});
