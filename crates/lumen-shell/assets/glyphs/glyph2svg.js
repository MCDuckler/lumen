// Runs MacShell's Glyph onPaint (Canvas 2D JS) against a recording context and writes SVGs.
const fs = require('fs');
const src = fs.readFileSync(process.argv[2], 'utf8');
const start = src.indexOf('onPaint: {') + 'onPaint: {'.length;
const end = src.lastIndexOf('}', src.lastIndexOf('}') - 1); // onPaint's closing brace (before component's)
const body = src.slice(start, end);
const paint0 = new Function('getContext', 'width', 'height', 'color', 'kind', 'level', 'flag', 'gl', 'requestPaint', body);
const paint = (ctx, ...a) => paint0(() => ctx, ...a);

function mul(a, b) { return [a[0]*b[0]+a[2]*b[1], a[1]*b[0]+a[3]*b[1], a[0]*b[2]+a[2]*b[3], a[1]*b[2]+a[3]*b[3], a[0]*b[4]+a[2]*b[5]+a[4], a[1]*b[4]+a[3]*b[5]+a[5]]; }
function make() {
  const st = { m: [1,0,0,1,0,0], lineWidth: 1, lineCap: 'butt', lineJoin: 'miter', globalAlpha: 1, comp: 'source-over', fill: '#fff', clip: null };
  const stack = []; let path = []; let cur = null; let start = null;
  const els = []; let defs = []; let nid = 0;
  const T = (x, y) => [st.m[0]*x + st.m[2]*y + st.m[4], st.m[1]*x + st.m[3]*y + st.m[5]];
  const f = n => +n.toFixed(3);
  const P = p => f(p[0]) + ' ' + f(p[1]);
  function moveRaw(p) { path.push('M' + P(p)); cur = p; start = p; }
  function lineRaw(p) { if (!cur) moveRaw(p); else { path.push('L' + P(p)); cur = p; } }
  function arcLocal(cx, cy, r, a0, a1, ccw) {
    let d = a1 - a0;
    if (!ccw) { if (d < 0) d = d % (2*Math.PI) + 2*Math.PI; if (a1 - a0 >= 2*Math.PI) d = 2*Math.PI; }
    else { if (d > 0) d = d % (2*Math.PI) - 2*Math.PI; if (a0 - a1 >= 2*Math.PI) d = -2*Math.PI; }
    if (Math.abs(a1 - a0) >= 2*Math.PI) d = ccw ? -2*Math.PI : 2*Math.PI;
    const p0 = T(cx + r*Math.cos(a0), cy + r*Math.sin(a0));
    if (!cur) moveRaw(p0); else lineRaw(p0);
    const n = Math.max(1, Math.ceil(Math.abs(d) / (Math.PI/2)));
    const step = d / n, k = 4/3*Math.tan(step/4);
    let a = a0;
    for (let i = 0; i < n; i++) {
      const b = a + step;
      const c1 = T(cx + r*(Math.cos(a) - k*Math.sin(a)), cy + r*(Math.sin(a) + k*Math.cos(a)));
      const c2 = T(cx + r*(Math.cos(b) + k*Math.sin(b)), cy + r*(Math.sin(b) - k*Math.cos(b)));
      const e = T(cx + r*Math.cos(b), cy + r*Math.sin(b));
      path.push('C' + P(c1) + ' ' + P(c2) + ' ' + P(e)); cur = e; a = b;
    }
  }
  // user-space last point, for arcTo
  let lastU = null;
  const scaleOf = () => Math.sqrt(Math.abs(st.m[0]*st.m[3] - st.m[1]*st.m[2]));
  function emit(kind) {
    if (!path.length) return;
    const d = path.join('');
    const alpha = st.globalAlpha;
    let attrs;
    if (kind === 'fill') attrs = `fill="${st.fill}"`;
    else attrs = `fill="none" stroke="${st.fill}" stroke-width="${f(st.lineWidth*scaleOf())}" stroke-linecap="${st.lineCap}" stroke-linejoin="${st.lineJoin}"`;
    if (st.comp === 'destination-out') {
      // Erase: mask everything drawn so far.
      const id = 'm' + (nid++);
      const op = kind === 'fill' ? `fill="#000" fill-opacity="${opacityOf(st.fill) * alpha}"` : `fill="none" stroke="#000" stroke-opacity="${alpha}" stroke-width="${f(st.lineWidth*scaleOf())}" stroke-linecap="${st.lineCap}" stroke-linejoin="${st.lineJoin}"`;
      defs.push(`<mask id="${id}" maskUnits="userSpaceOnUse" x="-50" y="-50" width="150" height="150"><rect x="-50" y="-50" width="150" height="150" fill="#fff"/>${st.clip ? `<g clip-path="url(#${st.clip})">` : ''}<path d="${d}" ${op}/>${st.clip ? '</g>' : ''}</mask>`);
      const inner = els.splice(0).join('');
      els.push(`<g mask="url(#${id})">${inner}</g>`);
      return;
    }
    const clip = st.clip ? ` clip-path="url(#${st.clip})"` : '';
    els.push(`<path d="${d}" ${attrs}${alpha < 1 ? ` opacity="${alpha}"` : ''}${clip}/>`);
  }
  function opacityOf(c) { const m = /rgba\([^,]+,[^,]+,[^,]+,\s*([\d.]+)\)/.exec(c); return m ? +m[1] : 1; }
  const ctx = {
    reset() {}, save() { stack.push(JSON.parse(JSON.stringify(st))); }, restore() { Object.assign(st, stack.pop()); },
    scale(x, y) { st.m = mul(st.m, [x,0,0,y,0,0]); }, translate(x, y) { st.m = mul(st.m, [1,0,0,1,x,y]); },
    rotate(a) { st.m = mul(st.m, [Math.cos(a), Math.sin(a), -Math.sin(a), Math.cos(a), 0, 0]); },
    beginPath() { path = []; cur = null; start = null; lastU = null; },
    moveTo(x, y) { moveRaw(T(x, y)); lastU = [x, y]; }, lineTo(x, y) { lineRaw(T(x, y)); lastU = [x, y]; },
    closePath() { if (path.length) path.push('Z'); cur = start; },
    bezierCurveTo(a, b, c, d, x, y) { if (!cur) moveRaw(T(a, b)); path.push('C' + P(T(a,b)) + ' ' + P(T(c,d)) + ' ' + P(T(x,y))); cur = T(x,y); lastU = [x, y]; },
    quadraticCurveTo(a, b, x, y) { if (!cur) moveRaw(T(a, b)); path.push('Q' + P(T(a,b)) + ' ' + P(T(x,y))); cur = T(x,y); lastU = [x, y]; },
    arc(cx, cy, r, a0, a1, ccw) { arcLocal(cx, cy, r, a0, a1, !!ccw); lastU = [cx + r*Math.cos(a1), cy + r*Math.sin(a1)]; },
    arcTo(x1, y1, x2, y2, r) {
      const [x0, y0] = lastU || [x1, y1];
      const v1 = [x0 - x1, y0 - y1], v2 = [x2 - x1, y2 - y1];
      const l1 = Math.hypot(...v1), l2 = Math.hypot(...v2);
      const cross = v1[0]*v2[1] - v1[1]*v2[0];
      if (l1 < 1e-9 || l2 < 1e-9 || Math.abs(cross) < 1e-9 || r === 0) { ctx.lineTo(x1, y1); return; }
      const cosA = (v1[0]*v2[0] + v1[1]*v2[1]) / (l1*l2); const ang = Math.acos(Math.max(-1, Math.min(1, cosA)));
      const t = r / Math.tan(ang/2);
      const p1 = [x1 + v1[0]/l1*t, y1 + v1[1]/l1*t], p2 = [x1 + v2[0]/l2*t, y1 + v2[1]/l2*t];
      const bis = [v1[0]/l1 + v2[0]/l2, v1[1]/l1 + v2[1]/l2]; const bl = Math.hypot(...bis);
      const dc = r / Math.sin(ang/2); const c = [x1 + bis[0]/bl*dc, y1 + bis[1]/bl*dc];
      ctx.lineTo(p1[0], p1[1]);
      const a0 = Math.atan2(p1[1]-c[1], p1[0]-c[0]), a1 = Math.atan2(p2[1]-c[1], p2[0]-c[0]);
      arcLocal(c[0], c[1], r, a0, a1, cross > 0);
      lastU = p2;
    },
    rect(x, y, w, h) { ctx.moveTo(x, y); ctx.lineTo(x+w, y); ctx.lineTo(x+w, y+h); ctx.lineTo(x, y+h); ctx.closePath(); },
    fill() { emit('fill'); }, stroke() { emit('stroke'); },
    clip() { const id = 'c' + (nid++); defs.push(`<clipPath id="${id}"><path d="${path.join('')}"/></clipPath>`); st.clip = id; },
  };
  Object.defineProperty(ctx, 'lineWidth', { get: () => st.lineWidth, set: v => st.lineWidth = v });
  Object.defineProperty(ctx, 'lineCap', { get: () => st.lineCap, set: v => st.lineCap = v });
  Object.defineProperty(ctx, 'lineJoin', { get: () => st.lineJoin, set: v => st.lineJoin = v });
  Object.defineProperty(ctx, 'globalAlpha', { get: () => st.globalAlpha, set: v => st.globalAlpha = v });
  Object.defineProperty(ctx, 'globalCompositeOperation', { get: () => st.comp, set: v => st.comp = v });
  Object.defineProperty(ctx, 'fillStyle', { get: () => st.fill, set: v => st.fill = (v === COLOR ? '#fff' : String(v)) });
  Object.defineProperty(ctx, 'strokeStyle', { get: () => st.fill, set: v => st.fill = (v === COLOR ? '#fff' : String(v)) });
  ctx.svg = () => `<svg xmlns="http://www.w3.org/2000/svg" width="18" height="18" viewBox="0 0 18 18"><defs>${defs.join('')}</defs>${els.join('')}</svg>\n`;
  return ctx;
}
const COLOR = { toString() { return '#fff'; } };
const kinds = [...new Set([...src.matchAll(/k === "([a-zA-Z_]+)"/g)].map(m => m[1]))];
const out = process.argv[3];
const variants = [];
for (const k of kinds) {
  if (k === 'wifi') { for (const l of [0,1,2,3]) variants.push([`wifi_${l}`, k, l, false]); variants.push(['wifi_off', k, 3, true]); }
  else if (k === 'ethernet') variants.push([k, k, 3, false]);
  else if (k === 'bluetooth') { variants.push([k, k, 3, false]); variants.push(['bluetooth_off', k, 3, true]); }
  else if (k === 'speaker' || k === 'volume') { for (const l of [0,1,2,3]) variants.push([`${k}_${l}`, k, l, false]); }
  else if (k === 'sun') { for (const l of [0,1,2,3]) variants.push([`sun_${l}`, k, l, false]); }
  else variants.push([k, k, 3, false]);
}
for (const [name, k, l, fl] of variants) {
  const ctx = make();
  try { paint(ctx, 18, 18, COLOR, k, l, fl, { zoom: 1 }); } catch (e) { console.error(name, e.message); continue; }
  fs.writeFileSync(`${out}/${name}.svg`, ctx.svg());
}
console.log(variants.length, 'glyphs');
