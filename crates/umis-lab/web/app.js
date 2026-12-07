// UMIS Fluid Lab dashboard. Vanilla JS, no build step. Talks to the lab engine over /api.
'use strict';

const $ = (s) => document.querySelector(s);
const $$ = (s) => [...document.querySelectorAll(s)];
const el = (tag, attrs = {}, ...kids) => {
  const e = document.createElement(tag);
  for (const [k, v] of Object.entries(attrs)) {
    if (k === 'class') e.className = v;
    else if (k.startsWith('on')) e.addEventListener(k.slice(2), v);
    else if (v !== undefined && v !== null) e.setAttribute(k, v);
  }
  for (const k of kids.flat()) if (k !== null && k !== undefined) e.append(k.nodeType ? k : document.createTextNode(k));
  return e;
};

const S = {
  meta: null,
  status: null,
  worldId: 0,
  frames: [],
  view: 0,
  live: true,
  layer: 'vort',
  ov: { zones: true, labels: true, tracers: true, halo: true, ghost: true },
  selZone: null,
  selNode: null,
  selCell: null,
  tab: 'net',
  logFilter: 'all',
  fields: new Map(),
  pending: new Map(),
  hist: null,
  hover: null,
  halo: [],
  lastRate: [],
};

// ---------------------------------------------------------------- api
async function api(path, opts) {
  const r = await fetch(path, opts);
  if (!r.ok) throw new Error(`${r.status}`);
  return r;
}
async function control(body) {
  try {
    await api('/api/control', { method: 'POST', headers: { 'content-type': 'application/json' }, body: JSON.stringify(body) });
  } catch (e) {
    toast(`control failed: ${e.message}`);
  }
}
function toast(msg, ok) {
  const t = $('#toast');
  t.textContent = msg;
  t.className = 'toast' + (ok ? ' ok' : '');
  clearTimeout(t._h);
  t._h = setTimeout(() => t.classList.add('hidden'), 4200);
}

async function loadMeta() {
  const j = await (await api('/api/meta')).json();
  S.meta = j.meta;
  S.status = j.status;
  if (!S.meta) return;
  const m = S.meta, c = m.config;
  $('#scene').textContent =
    `Lattice Boltzmann D2Q9 · ${m.world[0]}×${m.world[1]} cells · ${m.zones.length} zones of ${m.n}² · ${m.nodes.length} provers · ${c.proof === 'mock' ? 'mock proofs' : c.proof === 'p100' ? 'STARK P100' : 'STARK (test FRI)'} · ν ${m.viscosity.toFixed(3)}`;
  renderAttackTab();
  resize();
}

async function poll() {
  try {
    const st = await (await api('/api/status')).json();
    if (st.world_id !== S.worldId) {
      S.worldId = st.world_id;
      S.frames = [];
      S.fields.clear();
      S.view = 0;
      S.live = true;
      S.selZone = null;
      await loadMeta();
    }
    S.status = st;
    if (st.frames > S.frames.length) {
      const j = await (await api(`/api/frames?from=${S.frames.length}`)).json();
      if (j.world_id === S.worldId && j.from === S.frames.length) {
        S.frames.push(...j.frames);
        onNewFrames();
      }
    } else if (st.frames < S.frames.length) {
      // rewound: drop the cut branch
      S.frames.length = st.frames;
      for (const k of [...S.fields.keys()]) if (k >= st.frames) S.fields.delete(k);
      if (S.view >= st.frames) S.view = st.frames - 1;
      onNewFrames();
    }
    renderTop();
  } catch (e) {
    $('#scene').textContent = 'lab engine unreachable — is umis-lab running?';
  }
  setTimeout(poll, S.status && S.status.playing ? 450 : 900);
}

function onNewFrames() {
  const n = S.frames.length;
  const now = performance.now();
  S.lastRate.push([now, n]);
  while (S.lastRate.length > 2 && now - S.lastRate[0][0] > 60000) S.lastRate.shift();
  if (S.live && !S.hist) setView(n - 1);
  drawTimeline();
  renderSide();
}

// ---------------------------------------------------------------- frames & fields
async function field(i) {
  if (S.fields.has(i)) return S.fields.get(i);
  if (S.pending.has(i)) return S.pending.get(i);
  const f = S.frames[i];
  const p = (async () => {
    const buf = new Uint8Array(await (await api(`/api/field/${i}`)).arrayBuffer());
    const zs = f.zones;
    let diff = null, ghost = null;
    if (zs.some((z) => z.divergence > 0)) diff = new Uint8Array(await (await api(`/api/diff/${i}`)).arrayBuffer());
    if (zs.some((z) => z.ghost)) ghost = new Uint8Array(await (await api(`/api/ghost/${i}`)).arrayBuffer());
    const v = decode(buf);
    const out = { ...v, diff, ghost: ghost ? decode(ghost) : null };
    S.fields.set(i, out);
    S.pending.delete(i);
    if (S.fields.size > 260) {
      for (const k of S.fields.keys()) {
        if (Math.abs(k - S.view) > 120) { S.fields.delete(k); if (S.fields.size <= 220) break; }
      }
    }
    return out;
  })();
  S.pending.set(i, p);
  p.catch(() => S.pending.delete(i));
  return p;
}

function blur(a, w, h) {
  // separable [1 2 1]/4 smoothing: shows the flow's structure rather than fixed-point grain
  const t = new Float32Array(w * h), o = new Float32Array(w * h);
  for (let y = 0; y < h; y++) for (let x = 0; x < w; x++) {
    const k = y * w + x;
    t[k] = (a[y * w + Math.max(0, x - 1)] + 2 * a[k] + a[y * w + Math.min(w - 1, x + 1)]) / 4;
  }
  for (let y = 0; y < h; y++) for (let x = 0; x < w; x++) {
    const k = y * w + x;
    o[k] = (t[Math.max(0, y - 1) * w + x] + 2 * t[k] + t[Math.min(h - 1, y + 1) * w + x]) / 4;
  }
  return o;
}

function decode(buf) {
  const [w, h] = S.meta.world;
  const v = new Int16Array(buf.buffer, buf.byteOffset, (buf.byteLength / 2) | 0);
  const rho = new Float32Array(w * h), ux = new Float32Array(w * h), uy = new Float32Array(w * h);
  for (let k = 0; k < w * h; k++) {
    rho[k] = v[3 * k] / 32768;
    ux[k] = v[3 * k + 1] / 32768;
    uy[k] = v[3 * k + 2] / 32768;
  }
  const raw = new Float32Array(w * h);
  for (let y = 0; y < h; y++) {
    for (let x = 0; x < w; x++) {
      const xm = Math.max(0, x - 1), xp = Math.min(w - 1, x + 1), ym = Math.max(0, y - 1), yp = Math.min(h - 1, y + 1);
      const duy = (uy[y * w + xp] - uy[y * w + xm]) / (xp - xm);
      const dux = (ux[yp * w + x] - ux[ym * w + x]) / (yp - ym);
      raw[y * w + x] = duy - dux;
    }
  }
  return { rho: blur(rho, w, h), ux, uy, vort: blur(raw, w, h) };
}

async function setView(i) {
  if (!S.frames.length) return;
  i = Math.max(0, Math.min(S.frames.length - 1, i));
  S.view = i;
  const atEnd = i === S.frames.length - 1;
  $('#v-rewind').classList.toggle('hidden', atEnd || !!S.hist);
  $('#viewing').classList.toggle('hidden', atEnd && S.live);
  if (!(atEnd && S.live)) $('#viewing').textContent = `viewing generation ${S.frames[i].step} · ${S.frames.length - 1 - i} behind live`;
  try {
    const f = await field(i);
    if (S.view !== i) return;
    S.cur = f;
    drawField();
    if (i > 0 && S.frames[i - 1] && atEnd) haloPulse(S.frames[i - 1], S.frames[i]);
    drawOverlay();
    renderSide();
    drawTimeline();
  } catch (e) {
    /* frame fetch raced a rewind */
  }
}

// ---------------------------------------------------------------- colours
const BG = [7, 9, 13];
const mix = (a, b, t) => [a[0] + (b[0] - a[0]) * t, a[1] + (b[1] - a[1]) * t, a[2] + (b[2] - a[2]) * t];
function ramp(stops, t) {
  t = Math.max(0, Math.min(1, t));
  for (let k = 1; k < stops.length; k++) {
    if (t <= stops[k][0]) {
      const [t0, c0] = stops[k - 1], [t1, c1] = stops[k];
      return mix(c0, c1, (t - t0) / (t1 - t0));
    }
  }
  return stops[stops.length - 1][1];
}
const WARM = [[0, BG], [0.18, [70, 22, 30]], [0.45, [214, 64, 69]], [0.72, [250, 150, 70]], [1, [255, 240, 205]]];
const COOL = [[0, BG], [0.18, [14, 34, 70]], [0.45, [37, 99, 235]], [0.72, [56, 189, 248]], [1, [216, 245, 255]]];
const MAGMA = [[0, BG], [0.2, [36, 18, 70]], [0.45, [120, 32, 120]], [0.68, [222, 73, 104]], [0.86, [251, 150, 90]], [1, [252, 236, 180]]];
const DENS_LO = [[0, BG], [0.5, [30, 64, 175]], [1, [147, 197, 253]]];
const DENS_HI = [[0, BG], [0.5, [190, 24, 93]], [1, [251, 207, 232]]];

function colourAt(f, k, layer) {
  if (layer === 'speed') {
    const s = Math.hypot(f.ux[k], f.uy[k]);
    return ramp(MAGMA, Math.pow(s / 0.2, 0.8));
  }
  if (layer === 'density') {
    const d = Math.tanh(f.rho[k] / 0.03);
    return d >= 0 ? ramp(DENS_HI, d) : ramp(DENS_LO, -d);
  }
  // fixed-point grain sits below ~0.007; shear layers ~0.015; vortex cores 0.04+
  const w = f.vort[k];
  const t = Math.pow(Math.max(0, Math.abs(w) - 0.006) / 0.045, 0.75);
  return w >= 0 ? ramp(WARM, t) : ramp(COOL, t);
}

// ---------------------------------------------------------------- world canvas
const cvF = $('#cv-field'), cvT = $('#cv-trails'), cvO = $('#cv-over');
let off = null, offCtx = null, geo = { s: 1, ox: 0, oy: 0 };

function resize() {
  if (!S.meta) return;
  const st = $('#stage');
  const r = st.getBoundingClientRect();
  const dpr = window.devicePixelRatio || 1;
  for (const c of [cvF, cvT, cvO]) {
    c.width = Math.round(r.width * dpr);
    c.height = Math.round(r.height * dpr);
    c.style.width = r.width + 'px';
    c.style.height = r.height + 'px';
  }
  const [w, h] = S.meta.world;
  const s = Math.min(cvF.width / w, cvF.height / h);
  geo = { s, ox: (cvF.width - w * s) / 2, oy: (cvF.height - h * s) / 2, dpr };
  off = document.createElement('canvas');
  off.width = w;
  off.height = h;
  offCtx = off.getContext('2d');
  resetTracers();
  drawField();
  drawOverlay();
  drawTimeline();
  legend();
}
new ResizeObserver(() => { clearTimeout(resize._h); resize._h = setTimeout(resize, 80); }).observe($('#stage'));

function drawField() {
  if (!S.cur || !offCtx) return;
  const [w, h] = S.meta.world;
  const img = offCtx.createImageData(w, h);
  const f = S.cur, L = S.layer;
  const frame = S.frames[S.view];
  for (let k = 0; k < w * h; k++) {
    let c;
    if (L === 'trust' || L === 'diff') {
      const base = colourAt(f, k, 'vort');
      c = mix(BG, base, 0.35);
      if (L === 'diff' && f.diff && f.diff[k]) c = [251, 113, 133];
    } else c = colourAt(f, k, L);
    img.data[4 * k] = c[0];
    img.data[4 * k + 1] = c[1];
    img.data[4 * k + 2] = c[2];
    img.data[4 * k + 3] = 255;
  }
  offCtx.putImageData(img, 0, 0);
  const g = cvF.getContext('2d');
  g.fillStyle = '#05070a';
  g.fillRect(0, 0, cvF.width, cvF.height);
  g.imageSmoothingEnabled = true;
  g.imageSmoothingQuality = 'high';
  g.drawImage(off, geo.ox, geo.oy, w * geo.s, h * geo.s);
  if (L === 'trust' && frame) {
    const n = S.meta.n;
    for (const z of frame.zones) {
      const t = trustOf(z);
      g.fillStyle = cssVar(t.col, 0.38 + 0.25 * t.level);
      g.fillRect(geo.ox + z.point[0] * n * geo.s, geo.oy + z.point[1] * n * geo.s, n * geo.s, n * geo.s);
    }
  }
}

function cssVar(name, a) {
  const c = { flight: [56, 132, 140], good: [45, 212, 191], warn: [245, 181, 68], hot: [251, 146, 60], bad: [251, 113, 133], adv: [167, 139, 250], info: [96, 165, 250] }[name];
  return `rgba(${c[0]},${c[1]},${c[2]},${a})`;
}

function trustOf(z) {
  const m = S.meta;
  const spb = m.slots_per_beacon, L = m.config.proof_lag;
  const lag = z.tip_slot + 1 - z.proven_to;
  if (z.divergence > 0) return { col: 'bad', level: 1, lag, label: `${z.divergence} cells differ from the reference` };
  if (z.ghost) return { col: 'adv', level: 1, lag, label: 'an adversary claims another board' };
  if (lag <= 1) return { col: 'good', level: 0, lag, label: 'proven up to the live board' };
  if (lag <= 2 * spb) return { col: 'flight', level: 0, lag, label: `${lag} slots in the normal pipeline (committed, proof on its way)` };
  if (lag <= (L + 1) * spb) return { col: 'warn', level: lag / ((L + 1) * spb), lag, label: `${lag} slots committed, proof pending` };
  return { col: 'hot', level: 1, lag, label: `${lag} slots unproven: beyond the proof lag` };
}

function haloPulse(a, b) {
  if (!S.ov.halo) return;
  const n = S.meta.n, now = performance.now();
  const byPt = new Map(b.zones.map((z) => [z.point.join(','), z]));
  const prev = new Map(a.zones.map((z) => [z.id, z.tip_slot]));
  for (const z of b.zones) {
    if (z.tip_slot <= (prev.get(z.id) ?? 0)) continue;
    for (const [dx, dy] of [[1, 0], [0, 1]]) {
      const nb = byPt.get(`${z.point[0] + dx},${z.point[1] + dy}`);
      if (!nb) continue;
      const x = (z.point[0] + dx) * n, y = (z.point[1] + dy) * n;
      S.halo.push(dx ? { x0: x, y0: z.point[1] * n, x1: x, y1: z.point[1] * n + n, t: now } : { x0: z.point[0] * n, y0: y, x1: z.point[0] * n + n, y1: y, t: now });
    }
  }
}

function drawOverlay() {
  const g = cvO.getContext('2d');
  g.clearRect(0, 0, cvO.width, cvO.height);
  const frame = S.frames[S.view];
  if (!frame || !S.meta) return;
  const n = S.meta.n, s = geo.s, dpr = geo.dpr || 1;
  const X = (x) => geo.ox + x * s, Y = (y) => geo.oy + y * s;
  // adversary claims: the attacker's board, drawn in violet over its zone
  if (S.ov.ghost && S.cur && S.cur.ghost) {
    const [w, h] = S.meta.world;
    const img = offCtx.createImageData(w, h);
    const gf = S.cur.ghost;
    for (const z of frame.zones.filter((z) => z.ghost)) {
      for (let y = z.point[1] * n; y < (z.point[1] + 1) * n; y++) {
        for (let x = z.point[0] * n; x < (z.point[0] + 1) * n; x++) {
          const k = y * w + x;
          const a = Math.min(1, Math.max(0, Math.abs(gf.vort[k]) - 0.006) / 0.03);
          img.data[4 * k] = 196; img.data[4 * k + 1] = 170; img.data[4 * k + 2] = 255; img.data[4 * k + 3] = 40 + 200 * a;
        }
      }
    }
    const tmp = document.createElement('canvas');
    tmp.width = w; tmp.height = h;
    tmp.getContext('2d').putImageData(img, 0, 0);
    g.imageSmoothingEnabled = true;
    g.drawImage(tmp, geo.ox, geo.oy, w * s, h * s);
  }
  for (const z of frame.zones) {
    const x = X(z.point[0] * n), y = Y(z.point[1] * n), w = n * s;
    const t = trustOf(z);
    if (S.ov.zones) {
      g.strokeStyle = 'rgba(255,255,255,0.09)';
      g.lineWidth = 1 * dpr;
      g.strokeRect(x + 0.5, y + 0.5, w - 1, w - 1);
      if (t.col !== 'good' && t.col !== 'flight') {
        g.strokeStyle = cssVar(t.col, 0.85);
        g.lineWidth = (t.col === 'warn' ? 1.2 : 2.2) * dpr;
        g.setLineDash(t.col === 'warn' ? [5 * dpr, 4 * dpr] : t.col === 'adv' ? [2 * dpr, 3 * dpr] : []);
        g.strokeRect(x + 2 * dpr, y + 2 * dpr, w - 4 * dpr, w - 4 * dpr);
        g.setLineDash([]);
      }
      if (z.proving) {
        const ph = (performance.now() / 900) % 1;
        g.fillStyle = 'rgba(245,181,68,0.85)';
        g.fillRect(x + ph * (w - 14 * dpr), y + w - 3 * dpr, 14 * dpr, 2 * dpr);
      }
    }
    if (S.ov.labels && w > 46 * dpr) {
      g.font = `${10.5 * dpr}px ${getComputedStyle(document.body).getPropertyValue('--mono')}`;
      const txt = `z${z.id} · g${z.generation}`;
      const tw = g.measureText(txt).width;
      g.fillStyle = 'rgba(5,7,10,0.62)';
      g.fillRect(x + 4 * dpr, y + 4 * dpr, tw + 10 * dpr, 15 * dpr);
      g.fillStyle = t.col === 'good' || t.col === 'flight' ? 'rgba(230,235,242,0.85)' : cssVar(t.col, 1);
      g.fillText(txt, x + 9 * dpr, y + 15 * dpr);
    }
    if (S.selZone === z.id) {
      g.strokeStyle = 'rgba(255,255,255,0.9)';
      g.lineWidth = 2 * dpr;
      g.strokeRect(x + 1, y + 1, w - 2, w - 2);
    }
  }
  if (S.hover) {
    g.strokeStyle = 'rgba(255,255,255,0.9)';
    g.lineWidth = 1.2 * dpr;
    g.strokeRect(X(S.hover.x), Y(S.hover.y), s, s);
  }
}

// halo-exchange glows and tracers (animated)
let tracers = [];
function resetTracers() {
  if (!S.meta) return;
  const [w, h] = S.meta.world;
  const count = Math.min(3200, Math.round((w * h) / 9));
  tracers = Array.from({ length: count }, () => ({ x: Math.random() * w, y: Math.random() * h, a: Math.random() * 200 }));
  cvT.getContext('2d').clearRect(0, 0, cvT.width, cvT.height);
}
function sample(f, x, y) {
  const [w, h] = S.meta.world;
  const x0 = Math.max(0, Math.min(w - 2, Math.floor(x - 0.5))), y0 = Math.max(0, Math.min(h - 2, Math.floor(y - 0.5)));
  const fx = Math.max(0, Math.min(1, x - 0.5 - x0)), fy = Math.max(0, Math.min(1, y - 0.5 - y0));
  const k = y0 * w + x0;
  const l = (a) => (a[k] * (1 - fx) + a[k + 1] * fx) * (1 - fy) + (a[k + w] * (1 - fx) + a[k + w + 1] * fx) * fy;
  return [l(f.ux), l(f.uy)];
}
let lastT = performance.now();
function animate(t) {
  const dt = Math.min(0.05, (t - lastT) / 1000);
  lastT = t;
  const g = cvT.getContext('2d');
  if (S.meta && S.cur && S.ov.tracers && S.layer !== 'trust') {
    const [w, h] = S.meta.world;
    g.globalCompositeOperation = 'destination-out';
    g.fillStyle = 'rgba(0,0,0,0.085)';
    g.fillRect(0, 0, cvT.width, cvT.height);
    g.globalCompositeOperation = 'source-over';
    g.fillStyle = 'rgba(235,245,255,0.55)';
    const k = 55; // display cells per (lattice speed · second)
    const sz = Math.max(1, geo.s * 0.18);
    for (const p of tracers) {
      const [u, v] = sample(S.cur, p.x, p.y);
      p.x += u * k * dt;
      p.y += v * k * dt;
      p.a -= dt * 10;
      if (p.a <= 0 || p.x < 0 || p.y < 0 || p.x >= w || p.y >= h) {
        p.x = Math.random() * w; p.y = Math.random() * h; p.a = 8 + Math.random() * 20;
        continue;
      }
      if (Math.hypot(u, v) < 0.004) continue;
      g.fillRect(geo.ox + p.x * geo.s, geo.oy + p.y * geo.s, sz, sz);
    }
  } else g.clearRect(0, 0, cvT.width, cvT.height);
  // halo glows on top of the overlay
  if (S.halo.length || (S.frames[S.view] && S.frames[S.view].zones.some((z) => z.proving))) {
    drawOverlay();
    const go = cvO.getContext('2d');
    const now = performance.now();
    S.halo = S.halo.filter((e) => now - e.t < 900);
    for (const e of S.halo) {
      const a = 1 - (now - e.t) / 900;
      go.strokeStyle = `rgba(96,165,250,${0.7 * a})`;
      go.lineWidth = 2.2 * (geo.dpr || 1);
      go.shadowColor = 'rgba(96,165,250,0.9)';
      go.shadowBlur = 10 * a;
      go.beginPath();
      go.moveTo(geo.ox + e.x0 * geo.s, geo.oy + e.y0 * geo.s);
      go.lineTo(geo.ox + e.x1 * geo.s, geo.oy + e.y1 * geo.s);
      go.stroke();
      go.shadowBlur = 0;
    }
  }
  requestAnimationFrame(animate);
}
requestAnimationFrame(animate);

// hover lens with the D2Q9 glyph
const C9 = [[0, 0], [1, 0], [0, 1], [-1, 0], [0, -1], [1, 1], [-1, 1], [-1, -1], [1, -1]];
const W9 = [16, 4, 4, 4, 4, 1, 1, 1, 1].map((x) => x / 36);
function glyph(g, size) {
  const rho = g.reduce((a, b) => a + b, 0) || 1;
  const c = size / 2, base = size * 0.3;
  let svg = `<svg width="${size}" height="${size}" viewBox="0 0 ${size} ${size}"><circle cx="${c}" cy="${c}" r="${size * 0.46}" fill="none" stroke="rgba(255,255,255,0.06)"/>`;
  for (let i = 1; i < 9; i++) {
    const r = g[i] / (W9[i] * rho);
    const diag = C9[i][0] && C9[i][1];
    const len = Math.min(size * 0.47, base * (diag ? 1.12 : 1) * Math.max(0.15, 1 + 5 * (r - 1)));
    const [dx, dy] = C9[i];
    const nrm = Math.hypot(dx, dy);
    const x2 = c + (dx / nrm) * len, y2 = c + (dy / nrm) * len;
    const col = r >= 1 ? '#f5b544' : '#38bdf8';
    svg += `<line x1="${c}" y1="${c}" x2="${x2.toFixed(1)}" y2="${y2.toFixed(1)}" stroke="${col}" stroke-width="2.2" stroke-linecap="round"/>`;
    svg += `<circle cx="${x2.toFixed(1)}" cy="${y2.toFixed(1)}" r="2.4" fill="${col}"/>`;
  }
  const r0 = g[0] / (W9[0] * rho);
  svg += `<circle cx="${c}" cy="${c}" r="${(size * 0.07 * Math.max(0.3, Math.min(2, 1 + 5 * (r0 - 1)))).toFixed(1)}" fill="#e6ebf2"/></svg>`;
  return svg;
}
let lensReq = 0;
cvO.addEventListener('mousemove', (ev) => {
  if (!S.meta) return;
  const r = cvO.getBoundingClientRect(), dpr = geo.dpr || 1;
  const x = Math.floor(((ev.clientX - r.left) * dpr - geo.ox) / geo.s), y = Math.floor(((ev.clientY - r.top) * dpr - geo.oy) / geo.s);
  const [w, h] = S.meta.world;
  if (x < 0 || y < 0 || x >= w || y >= h) { S.hover = null; $('#lens').classList.add('hidden'); drawOverlay(); return; }
  S.hover = { x, y };
  drawOverlay();
  const id = ++lensReq;
  clearTimeout(cvO._h);
  cvO._h = setTimeout(async () => {
    try {
      const c = await (await api(`/api/cell/${S.view}?x=${x}&y=${y}`)).json();
      if (id !== lensReq) return;
      const L = $('#lens');
      L.innerHTML = lensHtml(c, x, y);
      L.classList.remove('hidden');
      const px = ev.clientX - r.left, py = ev.clientY - r.top;
      L.style.left = Math.min(r.width - 240, px + 18) + 'px';
      L.style.top = Math.max(4, Math.min(r.height - 250, py - 40)) + 'px';
    } catch (e) { $('#lens').classList.add('hidden'); }
  }, 60);
});
cvO.addEventListener('mouseleave', () => { S.hover = null; $('#lens').classList.add('hidden'); drawOverlay(); });
cvO.addEventListener('click', async () => {
  if (!S.hover) return;
  const n = S.meta.n;
  const z = S.meta.zones.find(([, p]) => p[0] === Math.floor(S.hover.x / n) && p[1] === Math.floor(S.hover.y / n));
  if (z) S.selZone = z[0];
  S.selCell = { ...S.hover };
  setTab('inspect');
  drawOverlay();
  renderSide();
  drawTimeline();
});

function lensHtml(c, x, y) {
  const u = Math.hypot(c.u[0], c.u[1]);
  return `<h4>cell (${x}, ${y}) · zone ${c.zone} ${c.diverged ? '<span class="tag bad">diverged</span>' : ''}</h4>
  ${glyph(c.g, 120)}
  <div class="kv"><span>density ρ</span><b>${c.rho.toFixed(4)}</b><span>velocity</span><b>${u.toFixed(4)} ∠ ${(Math.atan2(-c.u[1], c.u[0]) * 180 / Math.PI).toFixed(0)}°</b>
  <span>generation</span><b>${c.generation} (slot ${c.tip_slot})</b><span>g₀…g₈</span><b style="font-size:10px">${c.g.join(' ')}</b></div>
  <div class="muted" style="font-size:11px;margin-top:4px">arrows: the 9 lattice populations; amber above rest equilibrium, blue below (deviation ×5)</div>`;
}

function legend() {
  const L = $('#legend');
  const bar = (stops, flip) => {
    const cs = [];
    for (let k = 0; k <= 10; k++) cs.push(`rgb(${ramp(stops, k / 10).map(Math.round).join(',')})`);
    return `linear-gradient(90deg, ${(flip ? cs.reverse() : cs).join(',')})`;
  };
  const lay = S.layer;
  let h = '';
  if (lay === 'vort' || lay === 'trust' || lay === 'diff') {
    const cool = []; const warm = [];
    for (let k = 10; k >= 0; k--) cool.push(`rgb(${ramp(COOL, k / 10).map(Math.round).join(',')})`);
    for (let k = 0; k <= 10; k++) warm.push(`rgb(${ramp(WARM, k / 10).map(Math.round).join(',')})`);
    h += `<span>clockwise<span class="bar" style="background:linear-gradient(90deg,${cool.concat(warm).join(',')})"></span>anticlockwise vorticity</span>`;
  }
  if (lay === 'speed') h += `<span>0<span class="bar" style="background:${bar(MAGMA)}"></span>0.2 lattice units (|u|)</span>`;
  if (lay === 'density') h += `<span>ρ − 1: −3 %<span class="bar" style="background:linear-gradient(90deg, rgb(147,197,253), rgb(30,64,175), rgb(7,9,13), rgb(190,24,93), rgb(251,207,232))"></span>+3 % (pressure: sound waves and vortex cores)</span>`;
  if (lay === 'trust') h += `<span><b style="color:var(--good)">■</b> proven <b style="color:rgb(56,132,140)">■</b> in the pipeline <b style="color:var(--warn)">■</b> proof late <b style="color:var(--hot)">■</b> beyond L <b style="color:var(--bad)">■</b> diverged <b style="color:var(--adv)">■</b> contested</span>`;
  if (lay === 'diff') h += `<span><b style="color:var(--bad)">■</b> cells that differ from the monolithic reference simulation (always none on the honest view)</span>`;
  h += `<span class="muted">tracers: massless particles carried by the velocity field (×55 speed)</span>`;
  L.innerHTML = h;
}

// ---------------------------------------------------------------- timeline
const cvTL = $('#cv-tl');
let tlGeo = null;
function drawTimeline() {
  if (!S.meta) return;
  const dpr = window.devicePixelRatio || 1;
  const r = cvTL.getBoundingClientRect();
  cvTL.width = Math.round(r.width * dpr);
  cvTL.height = Math.round(r.height * dpr);
  const g = cvTL.getContext('2d');
  g.fillStyle = '#080b10';
  g.fillRect(0, 0, cvTL.width, cvTL.height);
  const N = S.frames.length, Z = S.meta.zones.length;
  if (!N) return;
  const lane = 18 * dpr, left = 30 * dpr;
  const W = cvTL.width - left - 4 * dpr, H = cvTL.height - lane - 2 * dpr;
  const per = Math.max(1, Math.ceil(N / W)); // frames per pixel column
  const cols = Math.ceil(N / per);
  const cw = Math.min(8 * dpr, W / cols);
  const rh = H / Z;
  tlGeo = { left, lane, cw, per, rh, dpr };
  const rank = { good: 0, flight: 1, warn: 2, hot: 3, adv: 4, bad: 5 };
  for (let c = 0; c < cols; c++) {
    for (let z = 0; z < Z; z++) {
      let worst = null;
      for (let i = c * per; i < Math.min(N, (c + 1) * per); i++) {
        const t = trustOf(S.frames[i].zones[z]);
        if (!worst || rank[t.col] > rank[worst.col] || (t.col === worst.col && t.level > worst.level)) worst = t;
      }
      g.fillStyle = cssVar(worst.col, worst.col === 'warn' ? 0.5 + 0.45 * worst.level : worst.col === 'good' ? 0.75 : worst.col === 'flight' ? 0.55 : 0.95);
      g.fillRect(left + c * cw, lane + z * rh, Math.max(1, cw - (cw > 3 * dpr ? 1 : 0)), Math.max(1, rh - (rh > 4 * dpr ? 1 : 0)));
    }
  }
  // zone labels
  g.fillStyle = '#5b6574';
  g.font = `${9 * dpr}px ui-monospace, monospace`;
  for (let z = 0; z < Z; z += Math.max(1, Math.ceil((10 * dpr) / rh))) g.fillText(`z${z}`, 2 * dpr, lane + z * rh + rh * 0.8);
  if (S.selZone !== null) {
    g.strokeStyle = 'rgba(255,255,255,0.7)';
    g.lineWidth = dpr;
    g.strokeRect(left, lane + S.selZone * rh, cols * cw, rh);
  }
  // markers
  const marks = { attack: ['◆', '#a78bfa'], rollback: ['▼', '#fb7185'], fault: ['●', '#f5b544'], slash: ['✓', '#2dd4bf'], proof_failed: ['✗', '#f43f5e'] };
  g.font = `${11 * dpr}px ui-sans-serif, system-ui`;
  let lastX = {};
  for (let i = 0; i < N; i++) {
    const f = S.frames[i];
    const x = left + Math.floor(i / per) * cw + cw / 2;
    const kinds = new Set(f.events.map((e) => e.kind));
    for (const a of f.attacks) if (a.step + 1 === f.step) kinds.add('attack');
    let off = 0;
    for (const k of ['attack', 'rollback', 'proof_failed', 'fault', 'slash']) {
      if (!kinds.has(k)) continue;
      if (lastX[k] !== undefined && x - lastX[k] < 7 * dpr) continue;
      lastX[k] = x;
      g.fillStyle = marks[k][1];
      g.fillText(marks[k][0], x - 4 * dpr + off, 13 * dpr);
      off += 0;
    }
  }
  // scrub head
  const hx = left + Math.floor(S.view / per) * cw + cw / 2;
  g.strokeStyle = S.view === N - 1 ? '#fb7185' : '#e6ebf2';
  g.lineWidth = 1.5 * dpr;
  g.beginPath(); g.moveTo(hx, 0); g.lineTo(hx, cvTL.height); g.stroke();
}
function tlFrameAt(ev) {
  const r = cvTL.getBoundingClientRect();
  const x = (ev.clientX - r.left) * tlGeo.dpr;
  return Math.max(0, Math.min(S.frames.length - 1, Math.floor((x - tlGeo.left) / tlGeo.cw) * tlGeo.per));
}
let dragging = false;
cvTL.addEventListener('mousedown', (ev) => { if (!tlGeo) return; dragging = true; stopHist(); goLive(false); setView(tlFrameAt(ev)); });
window.addEventListener('mousemove', (ev) => { if (dragging) setView(tlFrameAt(ev)); });
window.addEventListener('mouseup', () => { dragging = false; });

function goLive(on) {
  S.live = on;
  $('#v-live').classList.toggle('on', on);
  if (on) { stopHist(); setView(S.frames.length - 1); }
}
function stopHist() {
  if (S.hist) { clearInterval(S.hist); S.hist = null; $('#v-play').textContent = '▶ history'; }
}
$('#v-live').onclick = () => goLive(true);
$('#v-back').onclick = () => { goLive(false); stopHist(); setView(S.view - 1); };
$('#v-fwd').onclick = () => { stopHist(); setView(S.view + 1); };
$('#v-play').onclick = () => {
  if (S.hist) { stopHist(); return; }
  goLive(false);
  if (S.view >= S.frames.length - 1) S.view = Math.max(0, S.frames.length - 120);
  $('#v-play').textContent = '❚❚ history';
  const fps = +$('#v-fps').value;
  S.hist = setInterval(() => {
    if (S.view >= S.frames.length - 1) { stopHist(); goLive(true); return; }
    for (let k = 1; k <= 6; k++) field(S.view + k).catch(() => {});
    setView(S.view + 1);
  }, 1000 / fps);
};
$('#v-rewind').onclick = async () => {
  const f = S.frames[S.view];
  if (!confirm(`Rewind the network to generation ${f.step}? Frames after it are discarded; the network is rebuilt from genesis and replays the same commands (proofs come from the cache), then pauses here so you can try something else.`)) return;
  await control({ op: 'rewind', frame: S.view });
  toast(`rewinding to generation ${f.step}…`, true);
  goLive(true);
};

// ---------------------------------------------------------------- top bar & transport
function renderTop() {
  const st = S.status, f = S.frames[S.frames.length - 1];
  const b = $('#b-play');
  if (st) {
    b.textContent = st.playing ? '❚❚ Pause' : '▶ Run';
    b.classList.toggle('running', !!st.playing);
    $('#p-busy').classList.toggle('hidden', !st.busy);
    $('#p-busy').textContent = st.busy || '';
    if (st.error && st.error !== renderTop._err) toast(st.error);
    renderTop._err = st.error;
  }
  if (f) {
    $('#p-gen').textContent = `slot ${f.step} · gen ${Math.max(...f.zones.map((z) => z.generation))}`;
    $('#p-fin').textContent = `beacon ${f.head_slot} · final ${f.finalized_slot}`;
    $('#p-mem').textContent = `${(f.rss_mb / 1024).toFixed(1)} GB · cache ${st ? (st.cache_mb / 1024).toFixed(1) : '—'} GB`;
  }
  if (S.lastRate.length > 1) {
    const [t0, n0] = S.lastRate[0], [t1, n1] = S.lastRate[S.lastRate.length - 1];
    if (t1 > t0) $('#p-rate').textContent = `${(((n1 - n0) / (t1 - t0)) * 60000).toFixed(0)} gen/min`;
  }
}
$('#b-play').onclick = () => control({ op: S.status && S.status.playing ? 'pause' : 'play' });
$('#b-step').onclick = () => control({ op: 'step', count: 1 });
$('#b-step8').onclick = () => control({ op: 'step', count: 8 });
$('#pace').onchange = (e) => control({ op: 'speed', ms: +e.target.value });

$$('#layers button').forEach((b) => (b.onclick = () => {
  $$('#layers button').forEach((x) => x.classList.toggle('on', x === b));
  S.layer = b.dataset.layer;
  drawField(); drawOverlay(); legend();
}));
$$('#overlays button').forEach((b) => (b.onclick = () => {
  b.classList.toggle('on');
  S.ov[b.dataset.ov] = b.classList.contains('on');
  if (b.dataset.ov === 'tracers') cvT.getContext('2d').clearRect(0, 0, cvT.width, cvT.height);
  drawOverlay();
}));

document.addEventListener('keydown', (e) => {
  if (e.target.closest('input,select,dialog')) return;
  if (e.key === ' ') { e.preventDefault(); $('#b-play').click(); }
  if (e.key === 's' || e.key === 'S') $('#b-step').click();
  if (e.key === 'ArrowLeft') $('#v-back').click();
  if (e.key === 'ArrowRight') $('#v-fwd').click();
  if (e.key === 'l' || e.key === 'L') goLive(true);
});

// ---------------------------------------------------------------- side panel
function setTab(t) {
  S.tab = t;
  $$('#tabs button').forEach((b) => b.classList.toggle('on', b.dataset.tab === t));
  for (const k of ['net', 'attack', 'inspect', 'log']) $(`#tab-${k}`).classList.toggle('hidden', k !== t);
  renderSide();
}
$$('#tabs button').forEach((b) => (b.onclick = () => setTab(b.dataset.tab)));

function renderSide() {
  if (!S.meta || !S.frames.length) return;
  if (S.tab === 'net') renderNet();
  if (S.tab === 'attack') renderLedger();
  if (S.tab === 'inspect') renderInspect();
  if (S.tab === 'log') renderLog();
}

function renderNet() {
  const f = S.frames[S.view];
  const zs = f.zones;
  const proven = Math.min(...zs.map((z) => z.proven_to));
  const lagMax = Math.max(...zs.map((z) => z.tip_slot + 1 - z.proven_to));
  const div = zs.reduce((a, z) => a + z.divergence, 0);
  const proofs = f.nodes.reduce((a, n) => a + n.proved, 0);
  const failed = f.nodes.reduce((a, n) => a + n.failed, 0);
  const mb = f.nodes.reduce((a, n) => a + n.proof_mb, 0);
  const jobs = f.nodes.reduce((a, n) => a + n.jobs.length, 0);
  const t = $('#tab-net');
  t.innerHTML = '';
  t.append(
    el('h3', {}, 'World'),
    el('div', { class: 'stats' },
      stat(Math.max(...zs.map((z) => z.generation)), `generation (slot ${f.step})`), stat(proven ? proven - 1 : '—', 'slots proven everywhere ≤'), stat(lagMax, 'max unproven slots'),
      stat(f.finalized_slot, 'final beacon slot'), stat(div === 0 ? 'exact' : div, 'vs reference', div ? 'bad' : 'good'), stat(`${f.step_ms} ms`, 'last step')),
    el('h3', {}, `Provers · ${jobs} jobs in flight`),
    el('div', { class: 'stats' }, stat(proofs, 'proofs made'), stat(failed, 'proofs failed', failed ? 'bad' : null), stat(`${(mb / 1024).toFixed(2)} GB`, 'proof bytes')),
  );
  const grid = el('div', { class: 'nodes' });
  grid.style.marginTop = '8px';
  for (const n of f.nodes) {
    const adv = n.adversary.some((a) => !a.startsWith('withholds'));
    const job = n.jobs[0];
    const card = el('div', { class: `node${n.online ? '' : ' off'}${adv ? ' adv' : ''}`, title: n.id },
      el('div', { class: 'nm' }, el('span', {}, el('span', { class: 'dot' }), n.label), el('span', { class: 'muted', style: 'font-weight:400' }, n.online ? (adv ? 'rogue' : n.adversary.length ? 'refusing' : 'honest') : 'offline')),
      el('div', { class: `job${job ? '' : ' idle'}` }, job ? `${job[3] ? 'aggregating' : 'proving'} z${job[0]} s${job[1]}–${job[2] - 1} · ${(job[4] / 1000).toFixed(1)} s${n.jobs.length > 1 ? ` +${n.jobs.length - 1}` : ''}` : 'idle'),
      el('div', { class: 'meta' },
        el('span', {}, 'proofs ', el('b', {}, `${n.proved}`), n.failed ? el('b', { style: 'color:var(--bad)' }, ` ✗${n.failed}`) : null),
        el('span', {}, 'avg ', el('b', {}, n.avg_ms ? `${(n.avg_ms / 1000).toFixed(2)} s` : '—')),
        el('span', {}, 'minted ', el('b', {}, `${n.minted}`)),
        el('span', {}, 'stake ', el('b', { style: n.stake < 1000 ? 'color:var(--bad)' : '' }, `${n.stake}`))),
      el('div', { class: 'tags' }, ...n.adversary.map((a) => el('span', { class: 'tag adv' }, a)), n.observer ? el('span', { class: 'tag good' }, 'dashboard view') : null, n.group ? el('span', { class: 'tag warn' }, `partition ${n.group}`) : null),
    );
    if (job) card.append(el('div', { class: 'bar' }));
    card.onclick = () => { S.selNode = n.idx; setTab('attack'); };
    grid.append(card);
  }
  t.append(grid);
  t.append(el('p', { class: 'muted', style: 'font-size:12px;margin-top:12px' },
    `${S.meta.proof_preset}. Every prover is a full node: it follows every zone, mints when it ranks first, proves what it commits, re-executes everyone else's blocks and validates the beacon chain. One zone slot = one generation; ${S.meta.slots_per_beacon} slots per beacon slot; a commitment must be proven within L = ${S.meta.config.proof_lag} beacon slots.`));
}
function stat(v, k, cls) {
  return el('div', { class: 'stat' }, el('div', { class: 'v', style: cls ? `color:var(--${cls})` : '' }, `${v}`), el('div', { class: 'k' }, k));
}

function renderAttackTab() {
  const t = $('#tab-attack');
  t.innerHTML = '';
  if (!S.meta) return;
  const tgt = el('div', { class: 'target', id: 'atk-target' });
  t.append(el('h3', {}, 'Target'), tgt);
  const groups = { forgery: 'Forge the physics', liveness: 'Liveness', spam: 'Spam', network: 'Network faults' };
  for (const [g, title] of Object.entries(groups)) {
    const box = el('div', { class: 'atk-group' }, el('h3', {}, title));
    for (const a of S.meta.catalogue.filter((x) => x.group === g)) {
      const btn = el('button', { onclick: () => inject(a) }, 'Inject');
      box.append(el('div', { class: 'atk', title: `Expected: ${a.expect}` },
        el('div', { class: 't' }, a.title, el('span', { class: 'muted', style: 'font-weight:400;font-size:11px;margin-left:6px' }, a.target === 'zone' ? '→ zone' : a.target === 'node' ? '→ prover' : '')),
        btn, el('div', { class: 'w' }, a.what)));
    }
    t.append(box);
  }
  const sc = el('div', {}, el('h3', {}, 'Scenario playlists'));
  for (const s of S.meta.scenarios) {
    sc.append(el('div', { class: 'atk' }, el('div', { class: 't' }, s.title), el('button', { onclick: () => { control({ op: 'scenario', name: s.name }); control({ op: 'play' }); toast(`scenario “${s.title}” scheduled`, true); } }, 'Run'), el('div', { class: 'w' }, s.what)));
  }
  t.append(sc, el('h3', {}, 'Attack ledger'), el('div', { class: 'ledger', id: 'ledger' }));
  renderLedger();
}
function renderTarget() {
  const tgt = $('#atk-target');
  if (!tgt || !S.meta) return;
  tgt.innerHTML = '';
  const nodes = el('select', { onchange: (e) => (S.selNode = +e.target.value) });
  for (const [i, label] of S.meta.nodes) if (i !== 0) nodes.append(el('option', { value: i, ...(S.selNode === i ? { selected: '' } : {}) }, label));
  if (S.selNode === null || S.selNode === 0) S.selNode = 1;
  tgt.append(el('span', {}, 'zone ', el('b', {}, S.selZone === null ? 'click the map' : `z${S.selZone}`)), el('span', {}, 'prover '), nodes);
}
function inject(a) {
  const body = { op: 'inject', attack: { kind: a.kind } };
  if (a.target === 'zone') {
    if (S.selZone === null) { toast('click a zone on the map first'); return; }
    body.attack.zone = S.selZone;
  }
  if (a.target === 'node') body.attack.node = S.selNode;
  control(body);
  toast(`${a.title} injected${a.target === 'zone' ? ` in zone ${S.selZone}` : a.target === 'node' ? ` on p${S.selNode}` : ''} — expected: ${a.expect}`, true);
}
function renderLedger() {
  renderTarget();
  const L = $('#ledger');
  if (!L) return;
  const f = S.frames[S.frames.length - 1];
  L.innerHTML = '';
  if (!f || !f.attacks.length) { L.append(el('div', { class: 'muted' }, 'Nothing injected yet.')); return; }
  for (const a of [...f.attacks].reverse()) {
    const cls = { armed: 'adv', active: 'adv', detected: 'warn', recovered: 'good', absorbed: 'good', done: 'good', failed: 'bad' }[a.status] || '';
    const notes = el('ul', { class: 'notes' });
    const seen = new Set();
    for (const [g, n] of a.notes) {
      if (seen.has(n)) continue;
      seen.add(n);
      notes.append(el('li', {}, el('span', {}, `g${g}`), n));
    }
    const e = el('div', { class: `entry ${a.status}`, onclick: () => { goLive(false); const i = S.frames.findIndex((x) => x.step > a.step); setView(i < 0 ? S.frames.length - 1 : i); if (a.zone !== null) S.selZone = a.zone; } },
      el('div', { class: 'hdr' }, el('b', {}, `#${a.id} ${a.title}`), el('span', { class: `tag ${cls}` }, a.status)),
      el('div', { class: 'muted', style: 'font-size:11.5px' }, `generation ${a.step}${a.zone !== null ? ` · zone ${a.zone}` : ''}${a.node !== null ? ` · p${a.node}` : ''}${a.slot !== null ? ` · slot ${a.slot}` : ''}`),
      notes, el('div', { class: 'expect' }, `expected: ${a.expect}`));
    L.append(e);
  }
}

function renderInspect() {
  const t = $('#tab-inspect');
  t.innerHTML = '';
  const f = S.frames[S.view];
  if (S.selZone === null) { t.append(el('p', { class: 'muted' }, 'Click a zone (or a cell) on the map.')); return; }
  const z = f.zones[S.selZone];
  const tr = trustOf(z);
  t.append(el('h3', {}, `Zone ${z.id} at (${z.point[0]}, ${z.point[1]})`),
    el('div', { class: 'kvgrid' },
      el('span', {}, 'live board'), el('b', {}, `slot ${z.tip_slot} · generation ${z.generation}`),
      el('span', {}, 'minted by'), el('b', {}, z.minter === null ? '—' : `p${z.minter}`),
      el('span', {}, 'committed to'), el('b', {}, `${z.committed_to ? z.committed_to - 1 : '—'}`),
      el('span', {}, 'proven to'), el('b', { style: 'color:var(--good)' }, `${z.proven_to ? z.proven_to - 1 : '—'}`),
      el('span', {}, 'settled to'), el('b', {}, `${z.settled_to ? z.settled_to - 1 : '—'}`),
      el('span', {}, 'trust'), el('b', { style: `color:var(--${tr.col})` }, tr.label),
      el('span', {}, 'proving now'), el('b', {}, z.proving ? 'yes' : 'no')));
  const sp = el('canvas', { class: 'spark' });
  t.append(el('h3', {}, 'Unproven slots over time'), sp);
  requestAnimationFrame(() => spark(sp, S.selZone));
  if (S.selCell) {
    const box = el('div', {});
    t.append(el('h3', {}, `Cell (${S.selCell.x}, ${S.selCell.y}) — the D2Q9 lattice`), box);
    api(`/api/cell/${S.view}?x=${S.selCell.x}&y=${S.selCell.y}`).then((r) => r.json()).then((c) => {
      box.innerHTML = `${glyph(c.g, 180)}<div class="kvgrid" style="margin-top:6px">${c.g.map((v, i) => `<span>g${i} c=(${C9[i][0]},${-C9[i][1]})</span><b>${v} <span class="muted">(${((v / (W9[i] * c.g.reduce((a, b) => a + b, 0))) * 100 - 100).toFixed(2)} % vs rest)</span></b>`).join('')}</div>
      <p class="muted" style="font-size:12px">Each generation every population streams one cell along its velocity cᵢ, then collides toward the local equilibrium (BGK, ω = ${S.meta.omega.toFixed(3)}). The STARK proves exactly this integer update for every cell of the zone, the halo from the neighbours' proven borders, and the Poseidon2 roots that chain the slots.</p>`;
    }).catch(() => { box.textContent = 'cell data no longer kept for this frame'; });
  }
}
function spark(cv, zid) {
  const dpr = window.devicePixelRatio || 1;
  const r = cv.getBoundingClientRect();
  cv.width = r.width * dpr; cv.height = r.height * dpr;
  const g = cv.getContext('2d');
  const N = S.frames.length;
  const vals = S.frames.map((f) => f.zones[zid].tip_slot + 1 - f.zones[zid].proven_to);
  const mx = Math.max(4, ...vals);
  const lim = (S.meta.config.proof_lag + 1) * S.meta.slots_per_beacon;
  g.strokeStyle = 'rgba(251,146,60,0.5)';
  g.setLineDash([4, 4]);
  g.beginPath(); g.moveTo(0, cv.height * (1 - lim / mx)); g.lineTo(cv.width, cv.height * (1 - lim / mx)); g.stroke();
  g.setLineDash([]);
  g.strokeStyle = '#f5b544'; g.lineWidth = 1.5 * dpr;
  g.beginPath();
  vals.forEach((v, i) => { const x = (i / Math.max(1, N - 1)) * cv.width, y = cv.height * (1 - v / mx) - 1; i ? g.lineTo(x, y) : g.moveTo(x, y); });
  g.stroke();
  S.frames.forEach((f, i) => { if (f.zones[zid].divergence > 0 || f.zones[zid].ghost) { g.fillStyle = 'rgba(251,113,133,0.6)'; g.fillRect((i / Math.max(1, N - 1)) * cv.width, 0, 2, cv.height); } });
  const x = (S.view / Math.max(1, N - 1)) * cv.width;
  g.strokeStyle = '#e6ebf2'; g.beginPath(); g.moveTo(x, 0); g.lineTo(x, cv.height); g.stroke();
}

function renderLog() {
  const t = $('#tab-log');
  t.innerHTML = '';
  const fl = el('div', { class: 'filter' });
  for (const k of ['all', 'bad', 'warn', 'good']) fl.append(el('button', { class: S.logFilter === k ? 'primary' : '', onclick: () => { S.logFilter = k; renderLog(); } }, k));
  t.append(fl);
  const list = el('div', { class: 'log' });
  let count = 0;
  for (let i = S.frames.length - 1; i >= 0 && count < 400; i--) {
    for (const e of S.frames[i].events) {
      if (e.kind === 'proven' && S.logFilter !== 'all') continue;
      if (S.logFilter !== 'all' && e.sev !== S.logFilter) continue;
      if (e.kind === 'proven' && count > 60) continue;
      count++;
      list.append(el('div', { class: `ev ${e.sev}`, onclick: () => { goLive(false); setView(i); if (e.zone !== null) S.selZone = e.zone; } }, el('span', { class: 'g' }, `g${e.generation}`), e.text));
    }
  }
  if (!count) list.append(el('div', { class: 'muted' }, 'No events yet.'));
  t.append(list);
}

// ---------------------------------------------------------------- new world dialog
$('#b-settings').onclick = () => {
  const c = S.meta ? S.meta.config : {};
  const f = $('#cfg');
  f.rx.value = c.region ? c.region[0] : 6; f.ry.value = c.region ? c.region[1] : 4; f.n.value = c.n || 32;
  f.proof.value = c.proof || 'test'; f.provers.value = c.provers || 8; f.threads.value = c.threads || 8;
  f.preroll.value = c.preroll ?? 300; f.proof_lag.value = c.proof_lag || 2; f.seed.value = c.seed ?? 7; f.spc.value = c.slots_per_commit || 8;
  estimate();
  $('#dlg').showModal();
};
$('#cfg').addEventListener('input', estimate);
function estimate() {
  const f = $('#cfg');
  const zones = f.rx.value * f.ry.value, n = +f.n.value, thr = +f.threads.value;
  const unit = { mock: 0.015, test: 0.11, p100: 0.32 }[f.proof.value]; // core-seconds per 32² zone slot (measured)
  const perZone = unit * Math.max(1, n / 32);
  const sec = (zones * perZone * 8) / Math.max(1, thr) + zones * 0.012;
  const gb = f.proof.value === 'mock' ? 0.6 : (f.proof.value === 'p100' ? 3.2 : 1.2) * thr * Math.max(1, n / 32) * 0.9;
  $('#estimate').textContent = `${zones} zones · ${zones * n * n} cells · ≈ ${sec.toFixed(1)} s per generation (≈ ${(60 / sec).toFixed(0)} gen/min) · ≈ ${gb.toFixed(0)} GB peak`;
}
$('#dlg').addEventListener('close', () => {
  if ($('#dlg').returnValue !== 'ok') return;
  const f = $('#cfg');
  const config = { region: [+f.rx.value, +f.ry.value], n: +f.n.value, proof: f.proof.value, provers: +f.provers.value, threads: +f.threads.value, preroll: +f.preroll.value, proof_lag: +f.proof_lag.value, seed: +f.seed.value, cache_gb: 6, slots_per_commit: +f.spc.value };
  control({ op: 'reset', config });
  toast('building a new world…', true);
});

// ---------------------------------------------------------------- start
setTab('net');
poll();
