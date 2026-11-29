'use strict';
const test = require('node:test');
const assert = require('node:assert/strict');
const { start, feed } = require('./harness');
const F = require('./fixtures');

const noErrors = (p) => assert.deepEqual(p.errors.map(String), [], 'page raised script errors');

test('panel: idle before any run', async () => {
  const p = await start('panel.html');
  assert.match(p.text('#head'), /Watching for the drone/);
  assert.match(p.text('#body'), /No drone connected/);
  assert.equal(p.doc.body.dataset.view, 'idle');
  noErrors(p);
});

test('panel: asks Rust for history when the page is ready', async () => {
  const { open } = require('./harness');
  const p = open('panel.html');
  p.doc.dispatchEvent(new p.win.Event('DOMContentLoaded'));
  await p.flush();
  assert.ok(p.posted.some((m) => m.t === 'ready'), JSON.stringify(p.posted));
});

test('panel: copy run counts unique files, divides GB by destinations', async () => {
  const p = await start('panel.html', F.twoDestRunStart());
  assert.equal(p.doc.body.dataset.view, 'copy');
  assert.match(p.text('#head'), /Offloading drone/);
  assert.match(p.text('#head'), /COPYING/);
  // Totals cover both drives: 6 copies / 6.0 GB, shown as 3 files and 3.0 GB.
  assert.match(p.text('#body .stats'), /0\s*of 3 files/);
  assert.match(p.text('#body .stats'), /0\.0 of 3\.0 GB/);
  assert.match(p.text('#body .stats'), /each saved on 2 drives/);

  // File 1 lands on the Mac only: not yet checked "everywhere".
  await feed(p, F.copies([[0, 0]]));
  assert.match(p.text('#body .stats'), /0\s*of 3 files/);
  // ... then on the backup: now one unique file is done.
  await feed(p, F.copies([[0, 1]]).map((m) => ({ ...m, e: { ...m.e, done_files: 2, done_bytes: 1_000_000_000 } })));
  assert.match(p.text('#body .stats'), /1\s*of 3 files/);
  assert.match(p.text('#body .stats'), /0\.5 of 3\.0 GB/);
  assert.match(p.text('#body .stats'), /1 checked everywhere, 0 problems/);
  assert.match(p.text('#body .now'), /Now copying/);
  assert.match(p.text('#body .now'), /42 m up/);
  assert.match(p.text('#body .now'), /facing E/);
  assert.match(p.text('#body .now'), /to Backup1/);
  // The flight card names the place, parcel and count of files.
  assert.match(p.text('#body .fl'), /Flight 1/);
  assert.match(p.text('#body .fl'), /100 Example Rd/);
  assert.match(p.text('#body .fl'), /999-12-345A/);
  assert.match(p.text('#body .fl'), /2 photos, 1 video/);
  noErrors(p);
});

test('panel: single destination counts each file once and omits the drives line', async () => {
  F.reset();
  const p = await start('panel.html', [
    { at: F.at(), t: 'run_start' },
    F.ev({ type: 'flights', flights: [F.flight()] }),
    F.ev({ type: 'copy_start', destinations: F.dests(1), total_files: 3, total_bytes: 3_000_000_000 }),
    ...F.copies([[0, 0], [1, 0]]),
  ]);
  assert.match(p.text('#body .stats'), /2\s*of 3 files/);
  assert.doesNotMatch(p.text('#body .stats'), /each saved on/);
  assert.match(p.text('#body .stats'), /1\.0 of 3\.0 GB/);
});

test('panel: full copy to done shows tiles and finished flight', async () => {
  const run = [...F.twoDestRunStart(),
    ...F.copies([[0, 0], [0, 1], [1, 0], [1, 1], [2, 0], [2, 1]]),
    F.copyDone(),
    F.ev({ type: 'ejected', ok: true, note: null }),
    F.ev({ type: 'finished', safe_to_unplug: true }),
    { at: F.at(), t: 'run_end', error: null }];
  const p = await start('panel.html', run);
  assert.equal(p.doc.body.dataset.view, 'done');
  assert.match(p.text('#head'), /Copy complete/);
  assert.match(p.text('#head'), /Safe to unplug/);
  const tiles = p.$$('.tile').map((t) => t.textContent);
  assert.match(tiles[0], /3files saved/);
  assert.match(tiles[1], /3\.0GB/);
  assert.match(tiles[2], /1flight/);
  assert.match(p.text('#body .fl'), /checked/);
  // Videos in the run: the Still Grabber is offered; it posts on click.
  const grab = p.$('button.grabst');
  assert.ok(grab && /Grab stills from 1 video/.test(grab.textContent));
  grab.click();
  assert.deepEqual(p.posted.filter((m) => m.t === 'grab_stills').length, 1);
  noErrors(p);
});

test('panel: nothing new -> "Already saved" wipe ask -> wiping progress -> "Drone is empty"', async () => {
  F.reset();
  const p = await start('panel.html', [
    { at: F.at(), t: 'run_start' },
    F.ev({ type: 'nothing_new', model: 'Example Drone', files_on_drone: 3 }),
  ]);
  assert.equal(p.doc.body.dataset.view, 'nothing');
  assert.match(p.text('#head'), /Nothing new on the drone/);
  assert.match(p.text('#body'), /All 3 files on the drone were already copied and checked/);

  // The engine asks to clear it.
  await feed(p, [{ at: F.at(), t: 'wipe', q: F.wipeQ() }]);
  assert.equal(p.doc.body.dataset.view, 'wipe');
  assert.match(p.text('#head'), /Already saved/);
  assert.match(p.text('#head'), /3 files on the drone are already on the Mac/);
  assert.match(p.text('#head'), /ALL CHECKED/);
  assert.match(p.text('#body'), /Clear the drone\?/);
  assert.match(p.text('#body'), /3\.0/); // GB on drone ring
  assert.match(p.text('#body'), /Backup drive . Backup1/);
  assert.match(p.text('#body'), /1 flight . 2 photos . 1 videos/);
  const yes = p.$('button.danger');
  assert.match(yes.textContent, /Clear drone . 3 files/);

  // Answer: posts one message and locks the buttons.
  p.$('#always').checked = true;
  yes.click();
  assert.deepEqual(p.posted.filter((m) => m.t === 'wipe'), [{ t: 'wipe', clear: true, always: true }]);
  assert.ok(p.$$('.ans').every((b) => b.disabled));

  await feed(p, [{ at: F.at(), t: 'answered', which: 'wipe' }]);
  await feed(p, [F.ev({ type: 'wipe_progress', deleted: 1, total: 3 })]);
  assert.match(p.text('#head'), /Clearing the drone/);
  assert.match(p.text('#head'), /CLEARING/);
  assert.match(p.text('#body .stats'), /1\s*of 3 files cleared/);
  assert.match(p.text('#body .prog'), /33%/);
  assert.match(p.text('#foot'), /Keep the drone plugged in/);
  await feed(p, [F.ev({ type: 'wipe_progress', deleted: 3, total: 3 })]);
  assert.match(p.text('#body .prog'), /100%/);

  await feed(p, [
    F.ev({ type: 'wipe_done', deleted: 3, bytes: 3_000_000_000, kept: 0, errors: [] }),
    F.ev({ type: 'ejected', ok: true, note: null }),
    F.ev({ type: 'finished', safe_to_unplug: true }),
    { at: F.at(), t: 'run_end', error: null },
  ]);
  assert.equal(p.doc.body.dataset.view, 'done');
  assert.match(p.text('#head'), /Drone is empty/);
  const tiles = p.$$('.tile').map((t) => t.textContent);
  assert.match(tiles[0], /3files cleared/);
  assert.match(tiles[1], /3\.0GB freed/);
  assert.match(tiles[2], /0kept on drone/);
  assert.match(tiles[3], /total time/);
  assert.equal(p.$$('.notice.warn').length, 0);
  noErrors(p);
});

test('panel: wipe errors show a warning and the head is not "empty"', async () => {
  F.reset();
  const p = await start('panel.html', [
    { at: F.at(), t: 'run_start' },
    F.ev({ type: 'nothing_new', model: 'Example Drone', files_on_drone: 3 }),
    F.ev({ type: 'wipe_progress', deleted: 2, total: 3 }),
    F.ev({ type: 'wipe_done', deleted: 2, bytes: 2_000_000_000, kept: 1, errors: ['DJI_0003.MP4: busy'] }),
    F.ev({ type: 'finished', safe_to_unplug: true }),
    { at: F.at(), t: 'run_end', error: null },
  ]);
  assert.match(p.text('#head'), /Copy complete/);
  assert.doesNotMatch(p.text('#head'), /Drone is empty/);
  const tiles = p.$$('.tile').map((t) => t.textContent);
  assert.match(tiles[0], /2files cleared/);
  assert.match(tiles[1], /2\.0GB freed/);
  assert.match(tiles[2], /1kept on drone/);
  assert.match(p.text('.notice.warn'), /1 file could not be deleted and stay on the drone/);
});

test('panel: wipe ask lists files kept back', async () => {
  const q = F.wipeQ({ checked: [['Mac', 3, 3], ['Backup1', 1, 3]], kept: [['DJI_0002.JPG', 'not on Backup1'], ['DJI_0003.MP4', 'not on Backup1']] });
  const p = await start('panel.html', [...F.twoDestRunStart(), F.copyDone(), { at: F.at(), t: 'wipe', q }]);
  assert.match(p.text('#head'), /CHECK/);
  assert.doesNotMatch(p.text('#head'), /ALL CHECKED/);
  assert.match(p.text('.kept'), /0002: not on Backup1/);
  assert.match(p.text('#body'), /2 are not checked everywhere yet and stay on the drone/);
  p.$$('button.ans')[1].click();
  assert.deepEqual(p.posted.filter((m) => m.t === 'wipe'), [{ t: 'wipe', clear: false, always: false }]);
});

test('panel: file failure and errors are shown and block "Copy complete"', async () => {
  const p = await start('panel.html', [...F.twoDestRunStart(),
    F.ev({ type: 'file_failed', dest: 1, name: 'DJI_0002.JPG', error: 'hash mismatch' }),
    F.ev({ type: 'warning', message: 'Backup1 is almost full' }),
    F.ev({ type: 'error', message: 'Disk write failed.', keep_drone: true }),
    F.ev({ type: 'finished', safe_to_unplug: false }),
    { at: F.at(), t: 'run_end', error: 'disk write failed' }]);
  assert.match(p.text('#head'), /Stopped with a problem/);
  assert.match(p.text('#body'), /1 file failed to copy\. They stay on the drone\./);
  assert.match(p.text('#body'), /Backup1 is almost full/);
  assert.match(p.text('#body'), /Disk write failed\. Do not clear the drone\./);
  assert.match(p.text('#body'), /Nothing was deleted from the drone/);
});

test('panel: jobs question flow posts one choice per flight', async () => {
  const f1 = F.flight();
  const f2 = F.flight({ index: 1, num: 2, address: null, apn: null, centre: null, parcel_rings: [], photos: 1, videos: 0 });
  const run = [...F.twoDestRunStart().slice(0, 2), F.ev({ type: 'flights', flights: [f1, f2] }),
    F.ev({ type: 'copy_start', destinations: F.dests(2), total_files: 8, total_bytes: 8_000_000_000 }),
    F.copyDone({ copied: 4 }),
    F.ev({ type: 'finished', safe_to_unplug: true })];
  const p = await start('panel.html', run);
  const qs = [
    { flight: f1, preset: { client: null, library: false, promo: false, overlay: false }, recent_clients: ['Example Realty', 'Sample Farms'] },
    { flight: f2, preset: { client: 'Sample Farms', library: false, promo: true, overlay: false }, recent_clients: [] },
  ];
  await feed(p, [{ at: F.at(), t: 'jobs', qs }]);
  assert.equal(p.doc.body.dataset.jobs, '1');
  assert.match(p.text('#jobs'), /WHAT WERE THESE FLIGHTS FOR\?/);
  assert.match(p.text('#jobs'), /100 Example Rd/);
  assert.match(p.text('#jobs'), /Flight 2/);
  assert.deepEqual(p.$$('#recent option').map((o) => o.value), ['Example Realty', 'Sample Farms']);
  assert.match(p.text('#foot'), /Build deliveries/);
  assert.equal(p.$$('.job').length, 2);

  // Flight 1: pick Client and type a name; flight 2 keeps its preset.
  const [job1, job2] = p.$$('.job');
  const input1 = job1.querySelector('input[type=text]');
  assert.equal(input1.hidden, true);
  job1.querySelector('button').click(); // Client
  assert.equal(input1.hidden, false);
  input1.value = '  Example Realty  ';
  input1.dispatchEvent(new p.win.Event('input'));
  assert.equal(job2.querySelector('input[type=text]').value, 'Sample Farms');
  // Promo stays on for flight 2 (preset); Library toggles on.
  const btns2 = job2.querySelectorAll('button');
  assert.equal(btns2[2].getAttribute('aria-pressed'), 'true');
  btns2[1].click();
  assert.equal(btns2[1].getAttribute('aria-pressed'), 'true');

  // A progress re-render must not rebuild the question (typed text is kept).
  await feed(p, [F.ev({ type: 'log', line: 'hello' })]);
  assert.equal(p.$$('.job input[type=text]')[0].value, '  Example Realty  ');

  p.$$('#foot button.primary')[0].click();
  const posted = p.posted.filter((m) => m.t === 'jobs');
  assert.equal(posted.length, 1);
  assert.deepEqual(posted[0].choices, [
    { client: 'Example Realty', library: false, promo: false, overlay: false },
    { client: 'Sample Farms', library: true, promo: true, overlay: false },
  ]);
  assert.ok(p.$$('#foot button').every((b) => b.disabled));

  // Answered: the question goes away and flight cards say what was picked.
  await feed(p, [{ at: F.at(), t: 'answered', which: 'jobs', jobs: posted[0].choices }]);
  assert.equal(p.doc.body.dataset.jobs, '');
  assert.equal(p.$$('.job').length, 0);
  assert.match(p.text('#body'), /SAVED . BUILDING DELIVERIES/);
  assert.match(p.text('#body'), /For: client Example Realty/);
  assert.match(p.text('#body'), /For: client Sample Farms \+ library \+ promo/);
  noErrors(p);
});

test('panel: untouched jobs question answers "decide later" (null) for every flight', async () => {
  const f1 = F.flight();
  const p = await start('panel.html', [...F.twoDestRunStart(), F.copyDone(), F.ev({ type: 'finished', safe_to_unplug: true })]);
  await feed(p, [{ at: F.at(), t: 'jobs', qs: [{ flight: f1, preset: { client: null, library: false, promo: false, overlay: false }, recent_clients: [] }] }]);
  p.$('#foot button.primary').click();
  assert.deepEqual(p.posted.filter((m) => m.t === 'jobs')[0].choices, [null]);
});

test('panel: a new run_start resets the whole view', async () => {
  const p = await start('panel.html', [...F.twoDestRunStart(), F.copyDone(), F.ev({ type: 'finished', safe_to_unplug: true })]);
  assert.equal(p.doc.body.dataset.view, 'done');
  await feed(p, [{ at: F.at(), t: 'run_start' }]);
  assert.equal(p.doc.body.dataset.view, 'copy');
  assert.match(p.text('#head'), /Offloading drone/);
  assert.equal(p.$$('.fl').length, 0);
});

test('panel: hostile text from events is rendered as text, never markup', async () => {
  const evil = '<img src=x onerror="window.__pwned=1"><script>window.__pwned=1</script>';
  const f = F.flight({ address: evil, apn: evil, city: evil });
  const p = await start('panel.html', [
    { at: F.at(), t: 'run_start' },
    F.ev({ type: 'flights', flights: [f] }),
    F.ev({ type: 'copy_start', destinations: F.dests(1), total_files: 1, total_bytes: 10 }),
    F.ev({ type: 'warning', message: evil }),
    F.ev({ type: 'file_failed', dest: 0, name: evil, error: evil }),
  ]);
  assert.equal(p.win.__pwned, undefined);
  assert.equal(p.$$('#body img').length, 0);
  assert.equal(p.$$('#body script').length, 0);
  assert.ok(p.text('#body').includes(evil), 'shown verbatim as text');
});
