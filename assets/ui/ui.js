'use strict';
// Shared by the panel and the live map. Rust sends the run as a list of
// messages ({t:"ev", e:{type:"file_done",...}}, {t:"wipe", q}, ...); every
// window folds them into the same state, so one opened mid-run gets the
// whole history replayed and ends up identical.
// All text from events goes into the page with textContent, never as HTML.

const dj = (() => {
  const api = { S: null, brand: '', onMsg: null, onReset: null, render: null };
  let logId = 0;

  const fresh = () => ({
    started: null, found: null, nothingNew: null,
    flights: [], dests: [], totalFiles: 0, totalBytes: 0,
    doneFiles: 0, doneBytes: 0, perFlight: [], perFlightDest: [],
    last: null, prog: null, savedBytes: 0, samples: [], failed: [], copyDone: null,
    wipeQ: null, wipeAnswered: false, wipe: null, wipeDone: null,
    jobsQ: null, jobsAnswered: false, lastJobsQ: null, chosen: null, fileSeen: new Map(), filesChecked: 0, ejected: null, backups: [],
    warnings: [], errors: [], finished: null, end: null, log: [],
  });
  api.S = fresh();

  // ---- formatting ----
  const gb = (b) => (b / 1e9).toFixed(1);
  const clock = (ms) => new Date(ms).toLocaleTimeString([], { hour: 'numeric', minute: '2-digit' });
  const clockSec = (ms) => new Date(ms).toLocaleTimeString([], { hour12: false });
  const day = (ms) => new Date(ms).toLocaleDateString([], { weekday: 'short', month: 'short', day: 'numeric' }).replace(',', '');
  // "16:18" -> "4:18 PM"
  const hm12 = (s) => {
    const m = /^(\d{1,2}):(\d{2})/.exec(s || '');
    if (!m) return s || '';
    const h = +m[1];
    return `${h % 12 || 12}:${m[2]} ${h < 12 ? 'AM' : 'PM'}`;
  };
  const dur = (sec) => {
    sec = Math.max(0, Math.round(sec));
    if (sec < 60) return `${sec} s`;
    const m = Math.floor(sec / 60), s = sec % 60;
    return s ? `${m} min ${s} s` : `${m} min`;
  };
  const mmss = (sec) => {
    sec = Math.max(0, Math.round(sec));
    return `${Math.floor(sec / 60)}:${String(sec % 60).padStart(2, '0')}`;
  };
  const num = (n) => Number(n || 0).toLocaleString();
  // File names are shown by their number only ("0143"), like the camera counter.
  const fileNo = (name) => {
    const m = /(\d{3,})(?:_[A-Za-z]+)?\.[^.]+$/.exec(name || '');
    return m ? m[1].slice(-4) : String(name || '').replace(/^[A-Za-z]+_/, '');
  };
  const compass = (yaw) => ['N', 'NE', 'E', 'SE', 'S', 'SW', 'W', 'NW'][Math.round((((yaw % 360) + 360) % 360) / 45) % 8];
  const kindWord = (k) => (k === 'video' ? 'video' : k === 'photo' ? 'photo' : 'file');
  const files = (f) => f.photos + f.videos + f.other;
  const counts = (f) => {
    const p = [];
    if (f.photos) p.push(`${f.photos} photo${f.photos === 1 ? '' : 's'}`);
    if (f.videos) p.push(`${f.videos} video${f.videos === 1 ? '' : 's'}`);
    if (f.other) p.push(`${f.other} other`);
    return p.join(', ') || 'no files';
  };
  // Name a flight by where it was flown.
  const place = (f) => (f.address ? (f.city ? `${f.address}, ${f.city}` : f.address) : '');
  const title = (f) => place(f) || (f.apn ? `Parcel ${f.apn}` : `Flight ${f.num}`);
  // Unique files (each is copied once per drive).
  const uniqTotal = () => Math.round(api.S.totalFiles / ndest());
  const jobWords = (c) => {
    if (!c) return 'decide later';
    const w = [];
    if (c.client) w.push(`client ${c.client}`);
    if (c.library) w.push('library');
    if (c.promo) w.push('promo');
    if (c.overlay && c.client) w.push('parcel lines');
    return w.join(' + ') || 'decide later';
  };
  const destLabel = (i) => (api.S.dests[i] ? api.S.dests[i].label : '');

  // ---- derived numbers ----
  const ndest = () => Math.max(1, api.S.dests.length);
  const flightDone = (i) => {
    const S = api.S, f = S.flights[i];
    return !!S.copyDone || (f && S.perFlight[i] >= files(f) * ndest());
  };
  // 'done' | 'now' | 'part' | 'wait'
  const flightState = (i) => {
    const S = api.S;
    if (flightDone(i)) return 'done';
    if (S.last && S.last.flight === i) return 'now';
    return S.perFlight[i] > 0 ? 'part' : 'wait';
  };
  const flightFrac = (i) => {
    const f = api.S.flights[i];
    return f && files(f) ? Math.min(1, api.S.perFlight[i] / (files(f) * ndest())) : 0;
  };
  // Work is counted in bytes, twice per file: once for the copy pass, once
  // for the check pass (re-reading the copy). That keeps the bar moving
  // inside a 4 GB clip and never parks at 100% while the last file is checked.
  const liveCopy = () => { const p = api.S.prog; return p ? (p.phase === 'check' ? p.fileBytes : p.passDone) : 0; };
  const workDone = () => {
    const S = api.S, p = S.prog;
    return S.doneBytes * 2 + (p ? (p.phase === 'check' ? p.fileBytes + p.passDone : p.passDone) : 0);
  };
  const frac = () => (api.S.totalBytes ? Math.min(1, workDone() / (api.S.totalBytes * 2)) : api.S.copyDone ? 1 : 0);
  // Bytes saved so far, each file once (live inside the current file).
  const doneGB = () => gb((api.S.doneBytes + liveCopy()) / ndest());
  // Bytes per second (copy or check, whichever is running) over the last few seconds.
  const speed = () => {
    const s = api.S.samples;
    if (s.length < 2) return 0;
    const [t0, b0] = s[0], [t1, b1] = s[s.length - 1];
    return t1 > t0 ? ((b1 - b0) * 1000) / (t1 - t0) : 0;
  };
  const left = () => {
    const v = speed();
    return v > 0 ? (api.S.totalBytes * 2 - workDone()) / v : null;
  };
  // What the run saved: each file once, however many drives it went to.
  // Prefers the engine's own count; older senders get it worked out here.
  const saved = () => {
    const S = api.S, cd = S.copyDone, drv = ndest();
    if (cd && cd.unique_files > 0) return { files: cd.unique_files, bytes: cd.unique_bytes, drives: cd.drives || drv };
    if (S.filesChecked > 0) return { files: S.filesChecked, bytes: S.savedBytes, drives: drv };
    return { files: cd ? Math.round(cd.copied / drv) : 0, bytes: cd ? cd.bytes / drv : 0, drives: drv };
  };

  // ---- folding messages into the state ----
  function log(at, text, flight) {
    const L = api.S.log;
    const entry = { id: ++logId, at, text, flight, rev: 0 };
    L.push(entry);
    if (L.length > 400) L.splice(0, L.length - 400);
    return entry;
  }

  function ev(e, at) {
    const S = api.S;
    switch (e.type) {
      case 'drone_found':
        S.found = { ...e, at };
        log(at, `drone connected · ${num(e.new_files)} new files · ${gb(e.new_bytes)} GB`);
        break;
      case 'nothing_new':
        S.nothingNew = e;
        log(at, `nothing new on the drone (${num(e.files_on_drone)} files already copied)`);
        break;
      case 'flights':
        S.flights = e.flights;
        S.perFlight = e.flights.map(() => 0);
        S.perFlightDest = e.flights.map(() => []);
        log(at, `found ${e.flights.length} flight${e.flights.length === 1 ? '' : 's'}`);
        e.flights.forEach((f, i) => {
          if (f.apn) log(at, `matched parcel ${f.apn}`, i);
          if (f.city) log(at, `inside ${f.city} city limits`, i);
        });
        break;
      case 'copy_start':
        S.dests = e.destinations;
        S.totalFiles = e.total_files;
        S.totalBytes = e.total_bytes;
        log(at, `copying to ${e.destinations.map((d) => d.label).join(' and ')}`);
        break;
      case 'file_done': {
        S.doneFiles = e.done_files;
        S.doneBytes = e.done_bytes;
        if (S.perFlight[e.flight] != null) {
          S.perFlight[e.flight]++;
          const pd = S.perFlightDest[e.flight];
          pd[e.dest] = (pd[e.dest] || 0) + 1;
        }
        S.last = { ...e, at };
        S.prog = null;
        S.samples.push([at, workDone()]);
        while (S.samples.length > 2 && at - S.samples[0][0] > 4000) S.samples.shift();
        // One line per file: later copies of the same file add their drive to it.
        const key = `${e.flight}/${e.name}`;
        let seen = S.fileSeen.get(key);
        if (!seen) { seen = { dests: [], entry: null }; S.fileSeen.set(key, seen); }
        if (!seen.dests.includes(e.dest)) seen.dests.push(e.dest);
        if (seen.dests.length === ndest() && !seen.counted) { seen.counted = true; S.filesChecked++; S.savedBytes += e.bytes; }
        const to = S.dests.length > 1 ? ` · ${seen.dests.map(destLabel).join(' + ')}` : '';
        const text = `${kindWord(e.kind)} ${fileNo(e.name)} checked${to}`;
        if (seen.entry && S.log.includes(seen.entry)) { seen.entry.text = text; seen.entry.rev++; } else seen.entry = log(at, text, e.flight);
        break;
      }
      case 'copy_progress':
        S.prog = { dest: e.dest, flight: e.flight, name: e.name, phase: e.phase, passDone: e.pass_done, passTotal: e.pass_total, fileBytes: e.file_bytes, at };
        S.doneBytes = e.done_bytes;
        S.samples.push([at, workDone()]);
        while (S.samples.length > 2 && at - S.samples[0][0] > 4000) S.samples.shift();
        break;
      case 'file_failed':
        S.failed.push(e);
        S.prog = null;
        log(at, `FAILED ${fileNo(e.name)} (${destLabel(e.dest)}): ${e.error}`);
        break;
      case 'copy_done':
        S.copyDone = { ...e, at };
        S.prog = null;
        const sv = saved();
        log(at, `copy done · ${num(sv.files)} file${sv.files === 1 ? '' : 's'} saved${sv.drives > 1 ? `, each on ${sv.drives} drives` : ''}, ${num(e.already_there)} already there, ${num(e.failed)} failed`);
        break;
      case 'wipe_progress':
        S.wipe = e;
        break;
      case 'wipe_done':
        S.wipeDone = e;
        log(at, `drone cleared · ${num(e.deleted)} deleted, ${num(e.kept)} kept`);
        e.errors.forEach((x) => log(at, `clear: ${x}`));
        break;
      case 'ejected':
        S.ejected = e;
        log(at, e.ok ? 'ejected · safe to unplug' : `could not eject${e.note ? `: ${e.note}` : ''}`);
        break;
      case 'backup_done':
        S.backups.push(e);
        log(at, `backup to ${e.drive}: ${num(e.copied)} new (${gb(e.bytes)} GB), ${num(e.failed)} failed`);
        break;
      case 'warning':
        S.warnings.push(e.message);
        log(at, e.message);
        break;
      case 'error':
        S.errors.push(e);
        log(at, `ERROR ${e.message}`);
        break;
      case 'finished':
        S.finished = { ...e, at };
        log(at, e.safe_to_unplug ? 'finished · safe to unplug' : 'finished');
        break;
      case 'log':
        log(at, e.line);
        break;
    }
  }

  function apply(m) {
    const S = api.S;
    switch (m.t) {
      case 'run_start':
        api.S = fresh();
        api.S.started = m.at;
        if (api.onReset) api.onReset();
        break;
      case 'ev': ev(m.e, m.at); break;
      case 'wipe': S.wipeQ = m.q; break;
      case 'jobs': S.jobsQ = m.qs; S.lastJobsQ = m.qs; break;
      case 'answered':
        if (m.which === 'wipe') { S.wipeQ = null; S.wipeAnswered = true; } else {
          S.jobsQ = null; S.jobsAnswered = true;
          // flight number -> what was picked (null = decide later)
          if (m.jobs && S.lastJobsQ) {
            S.chosen = {};
            S.lastJobsQ.forEach((q, i) => { S.chosen[q.flight.num] = m.jobs[i] || null; });
          }
        }
        break;
      case 'run_end':
        S.end = { at: m.at, error: m.error };
        if (m.error) log(m.at, `stopped: ${m.error}`);
        break;
    }
    if (api.onMsg) api.onMsg(m);
  }

  let queued = false;
  function schedule() {
    if (queued || !api.render) return;
    queued = true;
    requestAnimationFrame(() => { queued = false; api.render(); });
  }

  // ---- called from Rust ----
  api.recv = (list) => { for (const m of list) apply(m); schedule(); };
  api.init = (opts, history) => {
    api.brand = (opts && opts.brand) || '';
    api.S = fresh();
    if (api.onReset) api.onReset();
    api.recv(history);
  };

  // ---- to Rust ----
  api.post = (msg) => window.ipc.postMessage(JSON.stringify(msg));

  // ---- DOM helpers (text always as text nodes) ----
  function add(el, kids) {
    for (const k of kids.flat(Infinity)) {
      if (k == null || k === false) continue;
      el.appendChild(typeof k === 'string' || typeof k === 'number' ? document.createTextNode(String(k)) : k);
    }
    return el;
  }
  api.h = (tag, props, ...kids) => {
    const el = document.createElement(tag);
    for (const [k, v] of Object.entries(props || {})) {
      if (v == null || v === false) continue;
      if (k.startsWith('on')) el.addEventListener(k.slice(2), v);
      else if (k === 'class') el.className = v;
      else if (k === 'style') el.style.cssText = v;
      else el.setAttribute(k, v === true ? '' : v);
    }
    return add(el, kids);
  };
  const NS = 'http://www.w3.org/2000/svg';
  api.svg = (tag, attrs, ...kids) => {
    const el = document.createElementNS(NS, tag);
    for (const [k, v] of Object.entries(attrs || {})) if (v != null) el.setAttribute(k, v);
    return add(el, kids);
  };
  // Rebuild a section only when what it shows has changed, so buttons are
  // not swapped out from under the pointer while files stream in.
  api.section = (el, key, build) => {
    if (el._key === key) return false;
    el._key = key;
    el.replaceChildren(...[build()].flat(Infinity).filter((x) => x != null && x !== false));
    return true;
  };

  // Small drawn marks (no icon fonts, no emoji).
  api.mark = (kind, size = 18, color) => {
    const s = api.svg;
    const p = { width: size, height: size, viewBox: '0 0 24 24', fill: 'none', 'aria-hidden': 'true' };
    switch (kind) {
      case 'check': return s('svg', { ...p, stroke: color || 'var(--green)', 'stroke-width': 2.4 }, s('path', { d: 'M5 12.5l4.5 4.5L19 7.5' }));
      case 'clock': return s('svg', { ...p, stroke: color || 'var(--accent)', 'stroke-width': 2 }, s('circle', { cx: 12, cy: 12, r: 8 }), s('path', { d: 'M12 8v4l3 2' }));
      case 'wait': return s('svg', { ...p, stroke: color || 'var(--faint)', 'stroke-width': 2 }, s('circle', { cx: 12, cy: 12, r: 8 }));
      case 'alert': return s('svg', { ...p, stroke: color || 'var(--amber)', 'stroke-width': 2.2 }, s('path', { d: 'M12 4l9 16H3z' }), s('path', { d: 'M12 10v4M12 17v.5' }));
      case 'box': return s('svg', { ...p, stroke: color || 'var(--muted)', 'stroke-width': 2 }, s('rect', { x: 4, y: 6, width: 16, height: 12, rx: 2 }), s('path', { d: 'M8 10h8M8 14h5' }));
      default: // the app mark: four rotors around a body
        return s('svg', { ...p, stroke: color || 'var(--accent)', 'stroke-width': 1.6 },
          s('circle', { cx: 5, cy: 5, r: 3 }), s('circle', { cx: 19, cy: 5, r: 3 }), s('circle', { cx: 5, cy: 19, r: 3 }), s('circle', { cx: 19, cy: 19, r: 3 }),
          s('rect', { x: 9, y: 9, width: 6, height: 6, rx: 1.5 }), s('path', { d: 'M7 7l2 2M17 7l-2 2M7 17l2-2M17 17l-2-2' }));
    }
  };

  // A stand-in preview of the file being copied (the panel never reads the
  // photo itself), labelled with its number.
  api.thumb = (name) => api.h('div', { class: 'thumb', 'aria-hidden': 'true' },
    api.svg('svg', { width: 92, height: 62, viewBox: '0 0 92 62' },
      api.svg('rect', { x: 10, y: 12, width: 44, height: 30, rx: 3, fill: 'none', stroke: 'var(--accent)', 'stroke-width': 2 }),
      api.svg('rect', { x: 58, y: 24, width: 22, height: 22, rx: 2, fill: '#3b4a37' })),
    api.h('span', null, name ? fileNo(name) : ''));

  Object.assign(api, { gb, clock, clockSec, day, hm12, dur, mmss, num, fileNo, compass, kindWord, uniqTotal, jobWords, files, counts, place, title, destLabel, ndest, flightDone, flightState, flightFrac, frac, speed, left, saved, doneGB, liveCopy });
  return api;
})();

// Ask Rust for the history once the page is ready.
window.addEventListener('DOMContentLoaded', () => dj.post({ t: 'ready' }));
