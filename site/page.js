// The page is the film: it starts by itself without sound, as browsers want it, and one click starts it over with sound.
const $ = s => document.querySelector(s), $$ = s => [...document.querySelectorAll(s)];
const cinema = $(".cinema"), frame = $(".frame"), video = $("video"), big = $(".big"), end = $(".end"), controls = $(".controls"), play = $("#play"), sound = $("#sound"), cc = $("#cc"), full = $("#full");
const calm = matchMedia("(prefers-reduced-motion: reduce)").matches, chapters = $$(".chapters button"), track = video.textTracks[0];
let away = false, timer, left = calm;
video.controls = false; controls.hidden = big.hidden = false; track.mode = "hidden";

const start = () => video.play().catch(() => {});
const toggle = () => { left = !video.paused; if (video.ended) return again(); video.paused ? start() : video.pause(); };
function again() { video.currentTime = 0; video.muted = false; left = false; start(); }
function wake() { cinema.classList.remove("idle"); clearTimeout(timer); timer = setTimeout(() => { if (!video.paused && !controls.matches(":hover") && !controls.contains(document.activeElement?.matches(":focus-visible") ? document.activeElement : null)) cinema.classList.add("idle"); }, 2400); }
function look() {
  const on = !video.paused && !video.ended, loud = !video.muted;
  cinema.classList.toggle("playing", on); cinema.classList.toggle("loud", loud); end.hidden = !video.ended;
  big.hidden = video.ended || (loud && on) || (loud && video.currentTime > 0); big.classList.toggle("aside", !video.paused);
  play.setAttribute("aria-label", on ? "Pause" : "Play"); sound.setAttribute("aria-label", loud ? "Turn the sound off" : "Turn the sound on"); wake();
}
for (const e of ["play", "pause", "ended", "volumechange", "seeked"]) video.addEventListener(e, look);
big.onclick = $("#again").onclick = () => { again(); play.focus({ focusVisible: false }); };
play.onclick = toggle; video.onclick = toggle; sound.onclick = () => video.muted = !video.muted;
cc.onclick = () => { const on = track.mode !== "showing"; track.mode = on ? "showing" : "hidden"; cc.setAttribute("aria-pressed", on); };
full.onclick = () => document.fullscreenElement ? document.exitFullscreen() : cinema.requestFullscreen ? cinema.requestFullscreen() : video.webkitEnterFullscreen?.();
chapters.forEach(b => b.onclick = () => { video.currentTime = +b.dataset.at + .05; left = false; start(); });
// After a click with the mouse, the space bar is for the film again and not for that button.
controls.addEventListener("click", e => e.detail && document.activeElement.blur());
for (const e of ["pointermove", "pointerdown", "focusin"]) cinema.addEventListener(e, wake);
addEventListener("keydown", e => {
  if (away || e.metaKey || e.ctrlKey || e.altKey) return;
  const k = e.key.toLowerCase(), on = e.target.closest?.("a, button");
  if ((k === " " && !on) || k === "k") toggle(); else if (k === "arrowright") video.currentTime += 5; else if (k === "arrowleft") video.currentTime -= 5;
  else if (k === "m") sound.click(); else if (k === "f") full.click(); else if (k === "c") cc.click(); else return;
  e.preventDefault(); wake();
});

// The line under the film, and the film's light around it.
const glow = $(".glow").getContext("2d", { alpha: false }); let last = -1, lit = 0, drawn = -1;
function paint(t) {
  requestAnimationFrame(paint); if (away) return; const now = video.currentTime;
  if (now !== drawn && t - lit > 90 && video.readyState > 1 && !video.seeking) { lit = t; drawn = now; glow.drawImage(video, 0, 0, 32, 18); }
  if (now === last) return; last = now;
  for (const b of chapters) { const a = +b.dataset.at, z = +b.dataset.to; b.firstChild.style.setProperty("--x", Math.min(1, Math.max(0, (now - a) / (z - a)))); if (now >= a && now < z && $(".now").textContent !== b.textContent) $(".now").textContent = b.textContent; }
}
requestAnimationFrame(paint);

// Scrolled past, the film waits. Back in sight it goes on, unless you had stopped it.
new IntersectionObserver(([e]) => { away = e.intersectionRatio < .3; if (away) video.pause(); else if (!left && !video.ended) start(); }, { threshold: [0, .3, .6] }).observe(frame);
const solid = () => $(".bar").classList.toggle("solid", scrollY > 40); addEventListener("scroll", solid, { passive: true }); solid();
video.muted = true; look();
