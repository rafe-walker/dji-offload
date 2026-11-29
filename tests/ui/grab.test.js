'use strict';
// The Grab stills & clips window: marking and cutting clips with the keys,
// and the tray cards for clips.

const test = require('node:test');
const assert = require('node:assert');
const { start } = require('./harness');

const CLIP = { id: 0, flight: 0, name: 'DJI_20261128154132_0001_D.MP4', no: '0001', secs: 10, fps: 30, frames: 300, w: 3840, h: 2160, size: '4K', mp: 8.3, color: null, lut: false, color_note: null, tele: false, srt: false, grabbed: 0, cut: 0 };
const FLIGHT = { num: 1, date: '28 Nov', title: 'Flight 1', apn: null, out: 'Flight-1 › Stills', clips_out: 'Flight-1 › Clips', client: false, rings: [] };

async function open() {
  const p = await start('grab.html');
  // jsdom has no layout or media playback
  p.win.HTMLElement.prototype.scrollIntoView = () => {};
  for (const m of ['load', 'pause']) p.win.HTMLMediaElement.prototype[m] = () => {};
  p.win.HTMLMediaElement.prototype.play = () => Promise.resolve();
  const gb = p.win.eval('gb');
  gb.recv([{ t: 'init', clips: [CLIP], flights: [FLIGHT], ffmpeg: true, hint: null, exiftool: true, start: { clip: 0, n: 0 } }]);
  await p.flush();
  const key = async (k, opts = {}) => {
    p.doc.dispatchEvent(new p.win.KeyboardEvent('keydown', { key: k, bubbles: true, ...opts }));
    await p.flush();
  };
  const cuts = () => p.posted.filter((m) => m.t === 'cut');
  return { p, gb, key, cuts };
}

test('grab: C starts a clip, C again cuts it from there to the playhead', async () => {
  const { p, gb, key, cuts } = await open();
  assert.match(p.text('#cutBtn'), /Cut clip/);
  await key('ArrowRight', { shiftKey: true }); // 1 s in: frame 30
  await key('c');
  assert.equal(gb.S.range.a, 30);
  assert.match(p.text('#toast'), /Clip started/);
  assert.match(p.text('#cutBtn'), /End clip/);
  assert.equal(p.$('.rng').hidden, false);
  await key('ArrowRight', { shiftKey: true });
  await key('ArrowRight', { shiftKey: true }); // frame 90
  await key('c');
  assert.deepEqual(cuts(), [{ t: 'cut', clip: 0, a: 30, b: 90 }]);
  // the range is let go, ready for the next clip
  assert.equal(gb.S.range.a, null);
  assert.match(p.text('#cutBtn'), /Cut clip/);
  assert.deepEqual(p.errors.map(String), []);
});

test('grab: I and O set the ends, X clears, too short is refused', async () => {
  const { p, gb, key, cuts } = await open();
  await key('ArrowRight', { shiftKey: true });
  await key('i');
  await key('ArrowRight', { shiftKey: true });
  await key('ArrowRight', { shiftKey: true });
  await key('ArrowRight', { shiftKey: true });
  await key('o');
  assert.deepEqual([gb.S.range.a, gb.S.range.b], [30, 120]);
  assert.match(p.text('#cutBtn'), /Save clip.*3\.0 s/);
  // the end can't come before the start
  await key('ArrowLeft', { shiftKey: true });
  await key('ArrowLeft', { shiftKey: true });
  await key('ArrowLeft', { shiftKey: true });
  await key('ArrowLeft', { shiftKey: true });
  await key('o');
  assert.equal(gb.S.range.b, 120);
  await key('c');
  assert.deepEqual(cuts(), [{ t: 'cut', clip: 0, a: 30, b: 120 }]);
  // X lets go of a marked clip
  await key('i');
  await key('x');
  assert.equal(gb.S.range.a, null);
  // under half a second: nothing is sent
  await key('c');
  await key('ArrowRight');
  await key('c');
  assert.equal(cuts().length, 1);
  assert.match(p.text('#toast'), /at least half a second/);
});

test('grab: Esc lets go of a marked clip before it closes the window', async () => {
  const { p, key } = await open();
  await key('c');
  await key('Escape');
  assert.equal(p.posted.filter((m) => m.t === 'close').length, 0);
  assert.match(p.text('#toast'), /Clip cleared/);
  await key('Escape');
  assert.equal(p.posted.filter((m) => m.t === 'close').length, 1);
});

test('grab: a clip in the tray shows its length, progress and size', async () => {
  const { p, gb } = await open();
  gb.recv([{ t: 'cut_started', gid: 7, clip: 0, n: 30, to: 269, name: 'x_clip_0001_f00030-f00269.mp4', live: 1 }]);
  await p.flush();
  assert.match(p.text('.still .dur'), /8\.0 s/);
  assert.match(p.text('.still .render'), /cutting 4K · 0%/);
  assert.match(p.text('#count'), /0 stills · 1 clip/);
  gb.recv([{ t: 'cut_progress', gid: 7, frac: 0.5 }]);
  await p.flush();
  assert.match(p.text('.still .render'), /50%/);
  gb.recv([{ t: 'grab_done', gid: 7, file: '/x.mp4', bytes: 41000000, gps: false, apn: null, ft: null, head: null, pitch: null, notes: [] }]);
  await p.flush();
  assert.equal(p.$('.still .render'), null);
  assert.match(p.text('.still .meta'), /4K · 41 MB/);
  assert.match(p.text('#traySum'), /1 clip.*clips to Clips/);
  // a cut clip is marked on the timeline
  assert.equal(p.$$('.cutbar').length, 1);
  gb.recv([{ t: 'removed', gid: 7, live: 0 }]);
  await p.flush();
  assert.match(p.text('#toast'), /Clips\/\.removed/);
  assert.equal(p.$$('.cutbar').length, 0);
  assert.deepEqual(p.errors.map(String), []);
});
