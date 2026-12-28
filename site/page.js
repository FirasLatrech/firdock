const $ = (s, at = document) => at.querySelector(s), $$ = (s, at = document) => [...at.querySelectorAll(s)];
const still = matchMedia("(prefers-reduced-motion: reduce)").matches, root = document.documentElement;
const clamp = (x, a = 0, b = 1) => Math.min(b, Math.max(a, x)), ease = x => x * x * (3 - 2 * x), part = (p, a, b) => clamp((p - a) / (b - a));
// How far a pinned section has been scrolled through, 0 to 1.
const through = el => { const r = el.getBoundingClientRect(); return clamp(-r.top / (r.height - innerHeight)); };
const near = el => { const r = el.getBoundingClientRect(); return r.top < innerHeight * 1.2 && r.bottom > -innerHeight * .2; };
const fit = c => { const d = Math.min(devicePixelRatio || 1, 2), w = c.clientWidth * d | 0, h = c.clientHeight * d | 0; if (c.width !== w || c.height !== h) { c.width = w; c.height = h; return true; } return false; };

/* 1. The ship */
const N = 120, harbour = $(".harbour"), ship = $("#ship"), sc = ship.getContext("2d"), frames = [];
let shown = -1;
if (!still) {
  const set = innerWidth * Math.min(devicePixelRatio || 1, 2) < 1100 ? "s" : "l";
  const load = i => frames[i] || (frames[i] = Object.assign(new Image(), { onload() { this.ok = true; if (Math.abs(i - shown) < 9 || shown < 0) shown = -2, tick(); }, src: `frames/${set}/${String(i + 1).padStart(3, "0")}.webp` }));
  // A rough film first, so it moves at once, then everything between.
  const order = []; for (const step of [16, 8, 4, 2, 1]) for (let i = 0; i < N; i += step) if (!order.includes(i)) order.push(i);
  load(0).decode().catch(() => {}).then(async () => { for (let k = 0; k < order.length; k += 6) await Promise.allSettled(order.slice(k, k + 6).map(i => load(i).decode())); });
}
function drawShip(p) {
  const want = Math.round(p * (N - 1)); let i = want;
  for (let d = 0; d < N; d++) { if (frames[want - d]?.ok) { i = want - d; break; } if (frames[want + d]?.ok) { i = want + d; break; } }
  if (!frames[i]?.ok || (i === shown && !fit(ship))) return;
  fit(ship); shown = i;
  const w = ship.width, h = ship.height, tall = w / h < 1.1;
  // On a phone the ship is close at first, and at the end the whole name fits.
  const end = ease(part(p, .45, .86)), wide = Math.max(w, h * 16 / 9), dw = tall ? w * (2.5 - 1.42 * end) : wide + (w * 1.02 - wide) * end, dh = dw * 9 / 16;
  sc.fillStyle = "#04050a"; sc.fillRect(0, 0, w, h);
  const y = tall ? h * .4 - dh * .56 : (h - dh) / 2;
  sc.drawImage(frames[i], (w - dw) / 2, y, dw, dh);
  if (dh < h) for (const [a, b] of [[y - 1, y + dh * .2], [y + dh + 1, y + dh * .8]]) { const g = sc.createLinearGradient(0, a, 0, b); g.addColorStop(0, "#04050a"); g.addColorStop(1, "#04050a00"); sc.fillStyle = g; sc.fillRect(0, Math.min(a, b), w, Math.abs(b - a)); }
}
const lines = [[$(".l1"), .2, .27, .42, .48], [$(".l2"), .52, .58, .68, .72]];
function sail() {
  const p = through(harbour); drawShip(part(p, .02, .93));
  harbour.style.setProperty("--gone", part(p, .05, .15)); harbour.style.setProperty("--veil", 1 - part(p, .7, .78));
  $(".opening").inert = p > .14;
  for (const [el, a, b, c, d] of lines) { const o = part(p, a, b) * (1 - part(p, c, d)); el.style.opacity = o; el.style.transform = `translateY(${(1 - part(p, a, b)) * 36 - part(p, c, d) * 36}px)`; }
}

/* 2. The race, in real time */
const track = $("#track"), go = $("#go"), lanes = { now: $(".now"), old: $(".old") }; let race = { now: 34, old: 558 }, run = 0;
function start() {
  const id = ++run, t0 = performance.now(), n = { now: $("[data-n=now]"), old: $("[data-n=old]") };
  const step = t => { if (id !== run) return; const gone = t - t0; let more = false;
    for (const k in race) { const x = clamp(gone / race[k]); lanes[k].style.setProperty("--x", x); n[k].textContent = Math.round(x * race[k]); more ||= x < 1; }
    if (more) requestAnimationFrame(step); else $("#race-said").textContent = `Now ${race.now} milliseconds, before ${race.old}.`; };
  for (const k in race) lanes[k].style.setProperty("--x", 0); requestAnimationFrame(step);
}
go.onclick = start;
$$(".pick button").forEach(b => b.onclick = () => { $$(".pick button").forEach(o => o.setAttribute("aria-pressed", o === b)); race = { now: +b.dataset.now, old: +b.dataset.old }; $("#cmd").textContent = b.dataset.cmd; start(); });
if (!still) new IntersectionObserver((e, o) => e[0].isIntersecting && (o.disconnect(), setTimeout(start, 350)), { threshold: .8 }).observe(track);

/* 3. The city: 252 windows, a megabyte each */
const city = $(".city"), sky = $("#sky"), g = sky.getContext("2d"), MB = 252;
let seed = 7; const rnd = () => (seed = seed * 16807 % 2147483647) / 2147483647;
const stars = Array.from({ length: 170 }, () => [rnd(), rnd() * .7, rnd()]);
let homes = [], windows = [], drawn = "";
function build() {
  seed = 11; homes = []; windows = []; const w = sky.width, h = sky.height, narrow = w / h < 1, cols = narrow ? 9 : 17, bw = w / cols, all = [];
  for (let i = 0; i < cols; i++) { const tall = h * (.13 + rnd() * .23) * (1 - .25 * Math.sin(i / (cols - 1) * Math.PI)), x = i * bw + bw * .06, wide = bw * .88; homes.push([x, tall, wide]);
    const k = narrow ? 3 : 4, cell = wide / (k + .6); for (let r = 0; r < Math.floor((tall - cell * .5) / cell); r++) for (let c = 0; c < k; c++) all.push([x + cell * (c + .42), tall - cell * (r + .55), cell * .62]); }
  while (all.length > MB) all.splice(rnd() * all.length | 0, 1);
  windows = all.map(a => [...a, rnd(), rnd()]).sort((a, b) => a[3] - b[3]);
}
function drawCity(p, time) {
  if (fit(sky) || !homes.length) { build(); drawn = ""; }
  const off = part(p, .16, .62), on = part(p, .84, .9), mb = Math.round(on ? MB * on : MB * (1 - off)), at = on ? 3 : p < .16 ? 0 : off < 1 ? 1 : 2;
  const key = mb + "|" + (time / 90 | 0); if (key === drawn) return; drawn = key;
  $("#mb").textContent = mb; if (city.dataset.at !== String(at)) { city.dataset.at = at; city.classList.toggle("asleep", at === 2); }
  const w = sky.width, h = sky.height, ground = h * .86, lit = mb / MB, G = g.createLinearGradient(0, 0, 0, ground);
  G.addColorStop(0, "#02030a"); G.addColorStop(1, `rgb(${6 + lit * 26},${10 + lit * 14},${26 + lit * 34})`); g.fillStyle = G; g.fillRect(0, 0, w, h);
  for (const [x, y, s] of stars) { g.globalAlpha = (1 - lit * .85) * (.35 + .65 * Math.abs(Math.sin(time / 1400 + s * 9))); g.fillStyle = "#cfe0ff"; const r = (.7 + s * 1.5) * h / 900; g.fillRect(x * w, y * h, r, r); } g.globalAlpha = 1;
  g.fillStyle = "#010208"; g.fillRect(0, ground, w, h);
  for (const [x, t, b] of homes) { g.fillStyle = "#060913"; g.fillRect(x, ground - t, b, t); }
  const share = windows.length * lit;
  windows.forEach(([x, t, s, , c], i) => { if (i >= share) { g.fillStyle = "#0c1120"; g.fillRect(x, ground - t, s, s); return; }
    const col = c > .86 ? "#79b4ff" : c > .4 ? "#ff8440" : "#ffb37f"; g.fillStyle = col; g.shadowColor = col; g.shadowBlur = s * .9; g.fillRect(x, ground - t, s, s); g.shadowBlur = 0;
    g.globalAlpha = .16; g.fillRect(x + Math.sin(time / 600 + t / 30) * s * .25, ground + t * .34, s, s * .5); g.globalAlpha = 1; });
}

/* 4. The logo */
const vessel = $(".vessel"), pieces = $$(".vessel button"), cards = $$(".cargo article");
const show = t => { pieces.forEach(b => { const me = b.dataset.t === t; b.classList.toggle("on", me); b.setAttribute("aria-pressed", me); }); cards.forEach(c => c.classList.toggle("on", c.dataset.t === t)); };
pieces.forEach(b => { b.onclick = () => show(b.dataset.t); b.onpointerenter = e => e.pointerType === "mouse" && show(b.dataset.t); }); show("addresses");
if (!still) { vessel.classList.add("wait"); new IntersectionObserver((e, o) => { if (e[0].isIntersecting) { o.disconnect(); vessel.classList.replace("wait", "land"); setTimeout(() => vessel.classList.remove("land"), 1800); } }, { threshold: .35 }).observe($(".deck")); }

/* 5. The switch */
let cuts = 400, busy = false; $("#lever").onclick = () => { if (busy) return; busy = true; root.classList.add("off");
  setTimeout(() => { root.classList.replace("off", "back"); $("#cuts").textContent = ++cuts; $("#cut-said").lastChild.textContent = " losses. One of the cuts was yours."; setTimeout(() => { root.classList.remove("back"); busy = false; }, still ? 0 : 520); }, still ? 500 : 1050); };

/* 6. The app */
const app = $(".app"), shots = $$(".shots img"), items = $$(".app li");
// Fetched as soon as the page itself is done, so they are there before the reader is.
const fetchShots = () => shots.forEach(s => s.loading = "eager"); document.readyState === "complete" ? fetchShots() : addEventListener("load", fetchShots);
function windowsTurn() {
  const raw = through(app) * shots.length - .5, low = Math.floor(raw), at = low + ease(part(raw - low, .3, .7)), now = clamp(Math.round(at), 0, shots.length - 1); items.forEach((li, i) => li.classList.toggle("on", i === now));
  shots.forEach((s, i) => { const d = i - clamp(at, 0, shots.length - 1); s.style.opacity = clamp(1.25 - Math.abs(d) * 1.7); s.style.zIndex = 9 - Math.abs(Math.round(d));
    s.style.transform = `translateY(-50%) translate3d(${d * 9}%, ${d * 62}%, ${-Math.abs(d) * 420}px) rotateY(${-13 + d * 9}deg) rotateX(${3 - d * 22}deg)`; });
}

/* 7. The film */
const screen_ = $(".screen"), video = $("video"), play = $(".play"); play.hidden = false;
play.onclick = () => { video.play(); video.focus(); }; video.onplay = () => screen_.classList.add("playing"); video.onended = () => screen_.classList.remove("playing");

const bar = $(".bar"), cut = $(".cut"), day = () => { const r = cut.getBoundingClientRect(); bar.classList.toggle("day", r.top < 36 && r.bottom > 36); };
addEventListener("scroll", day, { passive: true });
function tick() { if (still) return; if (near(harbour)) sail(); if (near(app)) windowsTurn(); }
if (still) { drawCity(.7, 0); addEventListener("resize", () => drawCity(.7, 0)); }
else { addEventListener("scroll", () => requestAnimationFrame(tick), { passive: true }); addEventListener("resize", () => { shown = -2; tick(); }); tick(); windowsTurn();
  let alive = false; const loop = t => { if (!alive) return; drawCity(through(city), t); requestAnimationFrame(loop); };
  new IntersectionObserver(e => { const was = alive; alive = e[0].isIntersecting; if (alive && !was) requestAnimationFrame(loop); }).observe(city); }
