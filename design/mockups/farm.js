(() => {
// IronFarm mockups: small helpers (no framework; a plain script so the pages open from disk). Line chart with a crosshair tooltip,
// tab routing by #hash, copy buttons and segmented controls.

const NS = "http://www.w3.org/2000/svg";
const el = (tag, attrs = {}, parent) => {
  const e = document.createElementNS(NS, tag);
  for (const [k, v] of Object.entries(attrs)) e.setAttribute(k, v);
  if (parent) parent.appendChild(e);
  return e;
};

// "Nice" axis maximum and step for 4-5 gridlines.
function niceScale(max) {
  const raw = max / 4, mag = 10 ** Math.floor(Math.log10(raw)), f = raw / mag;
  const step = (f <= 1 ? 1 : f <= 2 ? 2 : f <= 2.5 ? 2.5 : f <= 5 ? 5 : 10) * mag;
  return { step, max: Math.ceil(max / step) * step };
}

// One series over time: 2px line, faint area anchored to zero, recessive grid,
// crosshair + tooltip on hover/touch. points: [{x: Date, y: number}].
function lineChart(host, points, { height = 220, yFmt = (v) => v, xTick, xTip, yTip, title }) {
  const W = host.clientWidth || 700, H = height, L = 44, R = 8, T = 10, B = 26;
  const svg = el("svg", { viewBox: `0 0 ${W} ${H}`, role: "img", "aria-label": title || "chart" });
  host.appendChild(svg);
  const xs = points.map((p) => +p.x), x0 = Math.min(...xs), x1 = Math.max(...xs);
  const { step, max } = niceScale(Math.max(...points.map((p) => p.y)) * 1.05);
  const X = (t) => L + ((t - x0) / (x1 - x0)) * (W - L - R);
  const Y = (v) => T + (1 - v / max) * (H - T - B);
  for (let v = 0; v <= max + 1e-9; v += step) {
    el("line", { class: "grid-line", x1: L, x2: W - R, y1: Y(v), y2: Y(v) }, svg);
    const t = el("text", { class: "axis-label", x: L - 8, y: Y(v) + 4, "text-anchor": "end" }, svg);
    t.textContent = yFmt(v);
  }
  if (xTick) for (const { t, label } of xTick) {
    const tx = el("text", { class: "axis-label", x: X(+t), y: H - 6, "text-anchor": "middle" }, svg);
    tx.textContent = label;
  }
  const d = points.map((p, i) => `${i ? "L" : "M"}${X(+p.x).toFixed(1)},${Y(p.y).toFixed(1)}`).join("");
  el("path", { class: "area", d: `${d}L${X(x1)},${Y(0)}L${X(x0)},${Y(0)}Z` }, svg);
  el("path", { class: "line", d }, svg);
  const cross = el("line", { class: "cross", y1: T, y2: H - B, visibility: "hidden" }, svg);
  const dot = el("circle", { class: "dot", r: 4.5, visibility: "hidden" }, svg);
  const tip = document.createElement("div");
  tip.className = "tip"; tip.hidden = true; host.appendChild(tip);
  const hit = el("rect", { x: L, y: T, width: W - L - R, height: H - T - B, fill: "transparent" }, svg);
  const move = (ev) => {
    const r = svg.getBoundingClientRect(), s = W / r.width;
    const cx = ((ev.touches ? ev.touches[0].clientX : ev.clientX) - r.left) * s;
    const t = x0 + ((cx - L) / (W - L - R)) * (x1 - x0);
    let best = 0;
    for (let i = 1; i < points.length; i++) if (Math.abs(+points[i].x - t) < Math.abs(+points[best].x - t)) best = i;
    const p = points[best], px = X(+p.x), py = Y(p.y);
    cross.setAttribute("x1", px); cross.setAttribute("x2", px); cross.setAttribute("visibility", "visible");
    dot.setAttribute("cx", px); dot.setAttribute("cy", py); dot.setAttribute("visibility", "visible");
    tip.hidden = false;
    tip.innerHTML = `<span class="muted">${xTip(p.x)}</span><br><b>${yTip(p.y)}</b>`;
    tip.style.left = `${px / s}px`; tip.style.top = `${py / s}px`;
  };
  const leave = () => { tip.hidden = true; cross.setAttribute("visibility", "hidden"); dot.setAttribute("visibility", "hidden"); };
  hit.addEventListener("pointermove", move); hit.addEventListener("pointerdown", move); hit.addEventListener("pointerleave", leave);
}

// Pages switched by #hash (#overview, #runs ...): one HTML file, real back/forward.
function tabs(defaultTab) {
  const show = () => {
    const id = (location.hash || `#${defaultTab}`).slice(1);
    document.querySelectorAll("[data-page]").forEach((p) => (p.hidden = p.dataset.page !== id));
    document.querySelectorAll("nav.tabs a").forEach((a) => a.setAttribute("aria-current", a.hash === `#${id}` ? "page" : "false"));
    window.dispatchEvent(new CustomEvent("pageshown", { detail: id }));
  };
  window.addEventListener("hashchange", show);
  show();
}

function wireCopy() {
  document.addEventListener("click", async (e) => {
    const b = e.target.closest(".copy");
    if (!b) return;
    const text = b.parentElement.querySelector("code, .text")?.innerText ?? b.parentElement.innerText.replace(b.innerText, "").trim();
    try { await navigator.clipboard.writeText(text); b.textContent = "Copied"; setTimeout(() => (b.textContent = "Copy"), 1400); } catch {}
  });
}

// Segmented control: buttons with data-show="<selector>" reveal one of several blocks.
function wireSegments() {
  document.querySelectorAll(".seg").forEach((seg) => {
    seg.addEventListener("click", (e) => {
      const b = e.target.closest("button");
      if (!b) return;
      seg.querySelectorAll("button").forEach((x) => x.setAttribute("aria-pressed", x === b));
      const group = seg.dataset.group;
      document.querySelectorAll(`[data-seg="${group}"]`).forEach((blk) => (blk.hidden = blk.dataset.val !== b.dataset.val));
    });
  });
}

const fmtM = (v) => (v >= 1e9 ? `${(v / 1e9).toFixed(2)}B` : v >= 1e6 ? `${(v / 1e6).toFixed(v >= 1e8 ? 0 : 1)}M` : v >= 1e3 ? `${(v / 1e3).toFixed(0)}k` : `${v}`);

// Deterministic sample data (the pages say "sample data"): a smooth daily rhythm with dips.
function sample(n, base, wobble, seed = 7) {
  let s = seed;
  const rnd = () => ((s = (s * 1103515245 + 12345) % 2147483648) / 2147483648);
  return Array.from({ length: n }, (_, i) => base * (1 + wobble * Math.sin(i / 3.8) * 0.5 + (rnd() - 0.5) * wobble));
}

window.Farm = { lineChart, tabs, wireCopy, wireSegments, fmtM, sample };
})();
