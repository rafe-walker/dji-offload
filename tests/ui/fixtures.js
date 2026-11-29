'use strict';
// Realistic messages, shaped exactly like what src/gui/feed.rs (`Msg`,
// `Stamped`) serialises: {at, t:"ev", e:{type:...}}, {t:"wipe", q}, etc.
// Fictional data only (APN 999-12-345A, 100 Example Rd, near 31.91,-110.01).

const T0 = Date.UTC(2026, 10, 28, 23, 30, 0);
let clock = T0;
const at = (dt = 0) => (clock += dt);
const reset = () => { clock = T0; };

const ev = (e, dt = 50) => ({ at: at(dt), t: 'ev', e });

const flight = (over = {}) => ({
  index: 0, date: '2026-11-28', num: 1, start: '16:18', end: '16:41',
  photos: 2, videos: 1, other: 0, bytes: 1_200_000_000,
  folder: '2026-11-28/Flight-1_1618_APN-999-12-345A',
  apn: '999-12-345A', address: '100 Example Rd', acres: 4.5, city: null, county: 'Example County',
  centre: [31.91, -110.01],
  parcel_rings: [[[-110.0105, 31.9095], [-110.0095, 31.9095], [-110.0095, 31.9105], [-110.0105, 31.9105], [-110.0105, 31.9095]]],
  ...over,
});

const dests = (n) => [
  { label: 'Mac', path: '/Users/example/Drone', is_backup: false },
  ...(n > 1 ? [{ label: 'Backup1', path: '/Volumes/Backup1/Drone', is_backup: true }] : []),
];

const fileDone = (o) => ({
  type: 'file_done', dest: 0, flight: 0, name: 'DJI_0001.JPG', kind: 'photo', bytes: 100_000_000,
  done_files: 1, done_bytes: 100_000_000, lat: 31.9101, lon: -110.0101, yaw: 90, alt_m: 42.4, ...o,
});

// A full two-destination run of 3 unique files (2 photos, 1 video) = 6 copies.
function twoDestRunStart() {
  reset();
  return [
    { at: at(), t: 'run_start' },
    ev({ type: 'drone_found', model: 'Example Drone', mount: '/Volumes/DRONE', files: 3, new_files: 3, new_bytes: 3_000_000_000 }),
    ev({ type: 'flights', flights: [flight()] }),
    ev({ type: 'copy_start', destinations: dests(2), total_files: 6, total_bytes: 6_000_000_000 }),
  ];
}

const FILES = [
  ['DJI_0001.JPG', 'photo', 500_000_000],
  ['DJI_0002.JPG', 'photo', 500_000_000],
  ['DJI_0003.MP4', 'video', 2_000_000_000],
];

function copies(order) {
  // order: list of [fileIndex, dest]
  let files = 0, bytes = 0;
  return order.map(([i, d], k) => {
    const [name, kind, b] = FILES[i];
    files++; bytes += b;
    return ev(fileDone({ name, kind, bytes: b, dest: d, done_files: files, done_bytes: bytes, lat: 31.91 + i * 0.0001, lon: -110.01 + k * 0.0001 }), 60);
  });
}

const copyDone = (o = {}) => ev({ type: 'copy_done', copied: 6, bytes: 6_000_000_000, already_there: 0, failed: 0, seconds: 95, unique_files: 3, unique_bytes: 3_000_000_000, drives: 2, ...o });

// In-file progress, as src/offload.rs sends it (done_bytes = finished files so far).
const progress = (o = {}) => ev({
  type: 'copy_progress', dest: 0, flight: 0, name: 'DJI_0003.MP4', phase: 'copy',
  pass_done: 1_000_000_000, pass_total: 2_000_000_000, file_bytes: 2_000_000_000, done_bytes: 0, ...o,
}, 250);

const wipeQ = (o = {}) => ({
  files: 3, bytes: 3_000_000_000, photos: 2, videos: 1, flights: 1,
  checked: [['Mac', 3, 3], ['Backup1', 3, 3]], kept: [], ...o,
});

module.exports = { T0, at, reset, ev, flight, dests, fileDone, twoDestRunStart, copies, copyDone, progress, wipeQ, FILES };
