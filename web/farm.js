// IronFarm pages: shared helpers (plain script, no framework).
// Theme switching, a line chart with a crosshair tooltip, HTML escaping and number formats.
(() => {
  const NS = "http://www.w3.org/2000/svg";
  const svgEl = (tag, attrs = {}, parent) => {
    const e = document.createElementNS(NS, tag);
    for (const [k, v] of Object.entries(attrs)) e.setAttribute(k, v);
    if (parent) parent.appendChild(e);
    return e;
  };

  // ---- theme: "dark" | "light" | "system" (follows the computer's setting)
  const THEME_KEY = "ironfarm-theme";
  function applyTheme(t = localStorage.getItem(THEME_KEY) || "system") {
    if (t === "system") delete document.documentElement.dataset.theme;
    else document.documentElement.dataset.theme = t;
    window.dispatchEvent(new Event("themechange"));
  }
  function setTheme(t) { localStorage.setItem(THEME_KEY, t); applyTheme(t); }
  const theme = () => localStorage.getItem(THEME_KEY) || "system";
  matchMedia("(prefers-color-scheme: light)").addEventListener("change", () => theme() === "system" && applyTheme());
  applyTheme();

  // ---- text
  const esc = (s) => String(s ?? "").replace(/[&<>"']/g, (c) => ({ "&": "&amp;", "<": "&lt;", ">": "&gt;", '"': "&quot;", "'": "&#39;" })[c]);
  const num = (n) => (n ?? 0).toLocaleString("en");
  const short = (v) => {
    v = v ?? 0;
    if (v >= 1e9) return `${(v / 1e9).toFixed(2)}B`;
    if (v >= 1e6) return `${(v / 1e6).toFixed(v >= 1e8 ? 0 : 1)}M`;
    if (v >= 1e3) return `${Math.round(v / 1e3)}k`;
    return `${Math.round(v)}`;
  };
  const bytes = (b) => (b >= 1e9 ? `${(b / 1e9).toFixed(1)} GB` : b >= 1e6 ? `${(b / 1e6).toFixed(1)} MB` : `${Math.ceil((b || 0) / 1e3)} KB`);
  const ago = (t) => {
    if (!t) return "never";
    const d = Date.now() / 1000 - t;
    if (d < 90) return "just now";
    if (d < 5400) return `${Math.round(d / 60)} min ago`;
    if (d < 172800) return `${Math.round(d / 3600)} h ago`;
    return `${Math.round(d / 86400)} days ago`;
  };
  const clock = (t) => new Date(t * 1000).toLocaleTimeString("en-GB", { hour: "2-digit", minute: "2-digit" });
  const date = (t) => new Date(t * 1000).toLocaleDateString("en", { month: "short", day: "numeric" });

  // Status chips: always an icon and a word.
  const STATUS = {
    working: ["good", "✓", "Working"], idle: ["idle", "☾", "Idle"], paused: ["idle", "Ⅱ", "Paused"],
    quiet: ["warning", "!", "Quiet"], offline: ["critical", "×", "Offline"],
    active: ["run", "▶", "Running"], ended: ["idle", "■", "Finished"],
    preparing: ["run", "…", "Preparing"], failed: ["critical", "×", "Could not start"],
    verified: ["good", "✓", "Verified"], bfailed: ["critical", "×", "Failed"],
  };
  const chip = (key, label) => {
    const [cls, icon, word] = STATUS[key] || ["idle", "•", key];
    return `<span class="status ${cls}"><i>${icon}</i>${esc(label || word)}</span>`;
  };

  // ---- chart: one series over time; redraws on resize and theme change.
  function niceScale(max) {
    if (!(max > 0)) return { step: 1, max: 4 };
    const raw = max / 4, mag = 10 ** Math.floor(Math.log10(raw)), f = raw / mag;
    const step = (f <= 1 ? 1 : f <= 2 ? 2 : f <= 2.5 ? 2.5 : f <= 5 ? 5 : 10) * mag;
    return { step, max: Math.ceil(max / step) * step };
  }
  function lineChart(host, points, opts) {
    const draw = () => {
      host.innerHTML = "";
      if (!points.length) { host.innerHTML = `<div class="empty">No data yet.</div>`; return; }
      const { height = 220, yFmt = short, xTicks = [], xTip, yTip, title } = opts;
      const W = host.clientWidth || 700, H = height, L = 46, R = 10, T = 10, B = 26;
      const svg = svgEl("svg", { viewBox: `0 0 ${W} ${H}`, role: "img", "aria-label": title || "chart" });
      host.appendChild(svg);
      const x0 = +points[0].x, x1 = +points[points.length - 1].x || x0 + 1;
      const { step, max } = niceScale(Math.max(...points.map((p) => p.y)) * 1.05);
      const X = (t) => L + ((t - x0) / Math.max(1, x1 - x0)) * (W - L - R);
      const Y = (v) => T + (1 - v / max) * (H - T - B);
      for (let v = 0; v <= max + 1e-9; v += step) {
        svgEl("line", { class: "grid-line", x1: L, x2: W - R, y1: Y(v), y2: Y(v) }, svg);
        svgEl("text", { class: "axis-label", x: L - 8, y: Y(v) + 4, "text-anchor": "end" }, svg).textContent = v ? yFmt(v) : "0";
      }
      // Keep tick labels at least 64 px apart (phones get every other day).
      let lastX = -1e9;
      for (const { t, label } of xTicks) {
        const x = X(+t);
        if (x - lastX < 64) continue;
        lastX = x;
        svgEl("text", { class: "axis-label", x, y: H - 6, "text-anchor": "middle" }, svg).textContent = label;
      }
      const d = points.map((p, i) => `${i ? "L" : "M"}${X(+p.x).toFixed(1)},${Y(p.y).toFixed(1)}`).join("");
      svgEl("path", { class: "area", d: `${d}L${X(x1)},${Y(0)}L${X(x0)},${Y(0)}Z` }, svg);
      svgEl("path", { class: "line", d }, svg);
      const cross = svgEl("line", { class: "cross", y1: T, y2: H - B, visibility: "hidden" }, svg);
      const dot = svgEl("circle", { class: "dot", r: 4.5, visibility: "hidden" }, svg);
      const tip = document.createElement("div");
      tip.className = "tip"; tip.hidden = true; host.appendChild(tip);
      const hit = svgEl("rect", { x: L, y: T, width: W - L - R, height: H - T - B, fill: "transparent" }, svg);
      const move = (ev) => {
        const r = svg.getBoundingClientRect(), s = W / r.width;
        const t = x0 + ((((ev.touches ? ev.touches[0].clientX : ev.clientX) - r.left) * s - L) / (W - L - R)) * (x1 - x0);
        let best = 0;
        for (let i = 1; i < points.length; i++) if (Math.abs(+points[i].x - t) < Math.abs(+points[best].x - t)) best = i;
        const p = points[best], px = X(+p.x), py = Y(p.y);
        for (const [e, a] of [[cross, { x1: px, x2: px }], [dot, { cx: px, cy: py }]]) { for (const k in a) e.setAttribute(k, a[k]); e.setAttribute("visibility", "visible"); }
        tip.hidden = false;
        tip.innerHTML = `<span class="muted">${esc(xTip(p.x))}</span><br><b>${esc(yTip(p.y))}</b>`;
        tip.style.left = `${px / s}px`; tip.style.top = `${py / s}px`;
      };
      const leave = () => { tip.hidden = true; cross.setAttribute("visibility", "hidden"); dot.setAttribute("visibility", "hidden"); };
      hit.addEventListener("pointermove", move); hit.addEventListener("pointerdown", move); hit.addEventListener("pointerleave", leave);
    };
    draw();
    host._redraw = draw;
  }
  let resizeTimer;
  const redrawAll = () => document.querySelectorAll(".chart").forEach((c) => c._redraw && c._redraw());
  window.addEventListener("resize", () => { clearTimeout(resizeTimer); resizeTimer = setTimeout(redrawAll, 150); });
  window.addEventListener("themechange", redrawAll);

  // Segmented controls: <div class="seg" data-group="g"> buttons with data-val; blocks with data-seg="g" data-val="...".
  document.addEventListener("click", (e) => {
    const b = e.target.closest(".seg button");
    if (b) {
      const seg = b.closest(".seg");
      seg.querySelectorAll("button").forEach((x) => x.setAttribute("aria-pressed", x === b));
      document.querySelectorAll(`[data-seg="${seg.dataset.group}"]`).forEach((blk) => (blk.hidden = blk.dataset.val !== b.dataset.val));
      seg.dispatchEvent(new CustomEvent("segchange", { detail: b.dataset.val, bubbles: true }));
    }
    const c = e.target.closest(".copy");
    if (c) {
      const text = c.parentElement.querySelector("code")?.innerText || "";
      navigator.clipboard?.writeText(text).then(() => { c.textContent = "Copied"; setTimeout(() => (c.textContent = "Copy"), 1400); });
    }
  });

  window.Farm = { esc, num, short, bytes, ago, clock, date, chip, lineChart, setTheme, theme };
})();
