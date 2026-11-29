'use strict';
const test = require('node:test');
const assert = require('node:assert/strict');
const { start, feed } = require('./harness');
const F = require('./fixtures');

const lines = (p) => p.$$('#log li').map((li) => li.textContent.replace(/^\S+ \S*\s*/, ''));
const logText = (p) => p.$$('#log li').map((li) => li.textContent);

test('map: idle message before a run', async () => {
  const p = await start('map.html');
  assert.match(p.text('#empty'), /No drone connected/);
  assert.deepEqual(p.errors.map(String), []);
});

test('map: header summary, flight on the map and parcel outline', async () => {
  const p = await start('map.html', F.twoDestRunStart());
  assert.match(p.text('#top'), /EXAMPLE OFFLOAD/);
  assert.match(p.text('#top'), /1 flight/);
  assert.match(p.text('#top'), /3 files/);
  assert.match(p.text('#top'), /3\.0 GB/);
  assert.equal(p.$('#empty').hidden, true);
  assert.equal(p.$$('#map polygon.ring').length, 1);
  assert.deepEqual(p.errors.map(String), []);
});

test('map: one log line per file, updated in place as the second drive checks it', async () => {
  const p = await start('map.html', F.twoDestRunStart());
  const before = p.$$('#log li').length;
  await feed(p, F.copies([[0, 0]]));
  assert.equal(p.$$('#log li').length, before + 1);
  const li = p.$$('#log li')[0]; // newest first
  assert.match(li.textContent, /photo 0001 checked/);
  assert.match(li.textContent, /F1 /);
  assert.doesNotMatch(li.textContent, /Backup1/); // single destination: no drive list
  // The same file again on the other drive edits that very line.
  await feed(p, F.copies([[0, 1]]));
  assert.equal(p.$$('#log li').length, before + 1, 'no new line for the second copy');
  assert.equal(p.$$('#log li')[0], li, 'same DOM node, updated in place');
  assert.match(li.textContent, /photo 0001 checked . Mac \+ Backup1/);
  // A different file is a new line on top.
  await feed(p, F.copies([[1, 0]]));
  assert.equal(p.$$('#log li').length, before + 2);
  assert.match(p.$$('#log li')[0].textContent, /photo 0002 checked/);
  assert.match(p.$$('#log li')[1].textContent, /photo 0001 checked . Mac \+ Backup1/);
});

test('map: a batch with both copies of a file still makes one line; log and copy_done lines follow', async () => {
  const p = await start('map.html', F.twoDestRunStart());
  await feed(p, F.copies([[0, 0], [0, 1], [2, 0], [2, 1]]));
  const t = logText(p).join('\n');
  assert.equal((t.match(/photo 0001 checked/g) || []).length, 1);
  assert.equal((t.match(/video 0003 checked/g) || []).length, 1);
  await feed(p, [F.copyDone(), F.ev({ type: 'log', line: 'building flight folders' })]);
  assert.match(p.$$('#log li')[0].textContent, /building flight folders/);
  assert.match(p.$$('#log li')[1].textContent, /copy done . 3 files saved, each on 2 drives, 0 already there, 0 failed/);
});

test('map: video files get a clickable dot that asks for stills; photos a plain dot', async () => {
  const p = await start('map.html', F.twoDestRunStart());
  await feed(p, F.copies([[0, 0], [2, 0]]));
  assert.equal(p.$$('#map circle.dot').length, 2);
  const vid = p.$('#map circle.dot.vid');
  assert.ok(vid);
  vid.dispatchEvent(new p.win.MouseEvent('click', { bubbles: true }));
  assert.deepEqual(p.posted.filter((m) => m.t === 'grab_clip'), [{ t: 'grab_clip', flight: 0, name: 'DJI_0003.MP4' }]);
  // Seeing the same file land on the second drive adds no second dot.
  await feed(p, F.copies([[0, 1]]));
  assert.equal(p.$$('#map circle.dot').length, 2);
});

test('map: buttons post to Rust and "Clear drone" follows the wipe question', async () => {
  const p = await start('map.html', F.twoDestRunStart());
  const btns = p.$$('#rbtns button');
  assert.equal(btns[1].disabled, true);
  await feed(p, [F.copyDone(), { at: F.at(), t: 'wipe', q: F.wipeQ() }]);
  assert.equal(btns[1].disabled, false);
  btns[1].click();
  btns[0].click();
  assert.deepEqual(p.posted.map((m) => m.t).filter((t) => t !== 'ready'), ['show_panel', 'open_folder']);
  await feed(p, [{ at: F.at(), t: 'answered', which: 'wipe' }]);
  assert.equal(btns[1].disabled, true);
});

test('map: run_start clears the log and the dots', async () => {
  const p = await start('map.html', F.twoDestRunStart());
  await feed(p, F.copies([[0, 0], [1, 0]]));
  assert.ok(p.$$('#log li').length > 2);
  await feed(p, [{ at: F.at(), t: 'run_start' }]);
  assert.equal(p.$$('#log li').length, 0);
  assert.equal(p.$$('#map circle.dot').length, 0);
});

test('map: replaying history into a late-opened window gives the same log', async () => {
  const history = [...F.twoDestRunStart(), ...F.copies([[0, 0], [0, 1], [1, 0], [1, 1]]), F.copyDone()];
  const live = await start('map.html', F.twoDestRunStart());
  for (const m of history.slice(4)) await feed(live, [m]);
  const late = await start('map.html', history);
  assert.deepEqual(lines(late), lines(live));
});
