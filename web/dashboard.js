// IronFarm dashboard: renders each tab from the admin API (/api/admin/...).
// Logging in (username, password, Cloudflare Turnstile) gives a session cookie.
(() => {
  const F = window.Farm, esc = F.esc, app = document.getElementById("app");
  let page = "", timer = null, lastRun = null, me = null;

  async function api(path, opts = {}) {
    const headers = { "x-ironfarm": "1" };
    if (opts.json !== undefined) { headers["content-type"] = "application/json"; opts.body = JSON.stringify(opts.json); }
    const r = await fetch(path.startsWith("/api/") ? path : `/api/admin${path}`, { method: opts.method || (opts.body ? "POST" : "GET"), headers, body: opts.body, credentials: "same-origin" });
    const v = await r.json().catch(() => ({}));
    if (r.status === 401 && !path.startsWith("/api/auth/")) { login("Your session ended; log in again."); throw new Error("not logged in"); }
    if (!r.ok) throw new Error(v.error || `The farm answered ${r.status}`);
    return v;
  }

  // ---------- login, and creating the first account
  let authCfg = null, turnstileToken = "";
  async function loadTurnstile(host) {
    turnstileToken = "";
    if (!authCfg.turnstile_site_key) return;
    if (!window.turnstile) {
      await new Promise((ok, fail) => {
        const sc = document.createElement("script");
        sc.src = "https://challenges.cloudflare.com/turnstile/v0/api.js?render=explicit";
        sc.onload = ok; sc.onerror = () => fail(new Error("could not load the security check"));
        document.head.appendChild(sc);
      });
    }
    window.turnstile.render(host, { sitekey: authCfg.turnstile_site_key, theme: document.documentElement.dataset.theme === "light" ? "light" : "dark",
      callback: (t) => (turnstileToken = t), "expired-callback": () => (turnstileToken = ""), "error-callback": () => (turnstileToken = "") });
  }
  function screen(html) {
    clearInterval(timer);
    document.getElementById("tabs").hidden = true;
    document.getElementById("menu-btn").hidden = true;
    document.getElementById("foot").hidden = true;
    app.innerHTML = `<section class="card login">${html}</section>`;
  }
  async function login(msg = "") {
    authCfg = authCfg || (await (await fetch("/api/auth/config")).json());
    if (!authCfg.has_users) return setup();
    screen(`<h1>IronFarm</h1><p class="muted">Log in to manage the farm.</p>
      <form id="login-form">
        <label class="field"><span>Username</span><input name="username" autocomplete="username" required></label>
        <label class="field"><span>Password</span><input name="password" type="password" autocomplete="current-password" required></label>
        <div id="ts" style="margin:.2rem 0 .9rem"></div>
        <button class="btn primary">Log in</button><div class="error" id="err">${esc(msg)}</div></form>`);
    const f = document.getElementById("login-form");
    loadTurnstile(document.getElementById("ts")).catch((e) => (document.getElementById("err").textContent = e.message));
    f.onsubmit = async (e) => {
      e.preventDefault();
      const r = await fetch("/api/auth/login", { method: "POST", headers: { "content-type": "application/json" }, credentials: "same-origin",
        body: JSON.stringify({ username: f.username.value.trim(), password: f.password.value, turnstile: turnstileToken }) });
      const v = await r.json().catch(() => ({}));
      if (r.ok) { me = v.username; start(); return; }
      document.getElementById("err").textContent = v.error || `The farm answered ${r.status}`;
      f.password.value = "";
      if (window.turnstile) { window.turnstile.reset(); turnstileToken = ""; }
    };
  }
  function setup() {
    screen(`<h1>Create your account</h1><p class="muted">This farm has no account yet. Give the admin key (shown once when the server first started) and choose a username and password. This works only once.</p>
      <form id="setup-form">
        <label class="field"><span>Admin key</span><input name="key" type="password" autocomplete="off" placeholder="ifa_…" required></label>
        <label class="field"><span>Username</span><input name="username" autocomplete="username" required pattern="[A-Za-z0-9._-]{2,32}"></label>
        <label class="field"><span>Password</span><input name="password" type="password" autocomplete="new-password" required minlength="${authCfg.min_password}"><div class="hint">At least ${authCfg.min_password} characters.</div></label>
        <label class="field"><span>Password again</span><input name="again" type="password" autocomplete="new-password" required></label>
        <button class="btn primary">Create account</button><div class="error" id="err"></div></form>`);
    const f = document.getElementById("setup-form");
    f.onsubmit = async (e) => {
      e.preventDefault();
      if (f.password.value !== f.again.value) { document.getElementById("err").textContent = "The two passwords differ."; return; }
      const r = await fetch("/api/auth/setup", { method: "POST", headers: { "content-type": "application/json" }, credentials: "same-origin",
        body: JSON.stringify({ admin_key: f.key.value.trim(), username: f.username.value.trim(), password: f.password.value }) });
      const v = await r.json().catch(() => ({}));
      if (r.ok) { authCfg.has_users = true; me = v.username; start(); } else document.getElementById("err").textContent = v.error || `The farm answered ${r.status}`;
    };
  }

  // ---------- router
  const PAGES = { overview, runs, machines, keys, backups, settings };
  function start() {
    swReg().catch(() => {});
    document.getElementById("tabs").hidden = false;
    document.getElementById("menu-btn").hidden = false;
    document.getElementById("foot").hidden = false;
    window.onhashchange = show;
    show();
  }
  // Phones: the ☰ button opens the tabs; choosing one (or tapping elsewhere) closes them.
  const header = document.querySelector("header.top"), menuBtn = document.getElementById("menu-btn");
  const setMenu = (open) => { header.classList.toggle("open", open); menuBtn.setAttribute("aria-expanded", open); };
  menuBtn.onclick = (e) => { e.stopPropagation(); setMenu(!header.classList.contains("open")); };
  document.addEventListener("click", (e) => { if (!header.contains(e.target)) setMenu(false); });
  document.getElementById("tabs").addEventListener("click", (e) => { if (e.target.closest("a")) setMenu(false); });

  function show() {
    setMenu(false);
    page = (location.hash || "#overview").slice(1);
    if (!PAGES[page]) page = "overview";
    document.querySelectorAll("#tabs a").forEach((a) => a.setAttribute("aria-current", a.hash === `#${page}` ? "page" : "false"));
    clearInterval(timer);
    lastRate = "";
    app.innerHTML = `<p class="muted">Loading…</p>`;
    refresh(true);
    if (["overview", "machines"].includes(page)) timer = setInterval(() => refresh(false), 10000);
  }
  async function refresh(first) {
    try {
      await PAGES[page](first);
      document.getElementById("foot-left").textContent = `IronFarm · ${location.host}`;
      document.getElementById("foot-right").textContent = `Updated ${new Date().toLocaleTimeString("en-GB", { hour: "2-digit", minute: "2-digit" })}${timer ? " · refreshes every 10 s" : ""}`;
    } catch (e) {
      if (e.message !== "not logged in") app.insertAdjacentHTML("afterbegin", `<div class="alert"><span class="status warning"><i>!</i>Problem</span><span class="msg">${esc(e.message)}</span></div>`);
    }
  }
  // Refreshes swap in only the parts of the page that changed, so nothing jumps.
  // A chart already drawn is kept (moved into the new card) unless its data changed.
  function patch(host, html) {
    const tpl = document.createElement("template");
    tpl.innerHTML = html.trim();
    const fresh = [...tpl.content.children], old = [...host.children];
    if (fresh.length !== old.length || old.some((o, i) => o.tagName !== fresh[i].tagName)) { host.replaceChildren(...fresh); return; }
    fresh.forEach((n, i) => {
      const o = old[i], bare = o.cloneNode(true);
      bare.querySelectorAll(".chart").forEach((c) => c.replaceChildren());
      if (bare.outerHTML === n.outerHTML) return;
      n.querySelectorAll(".chart[id]").forEach((c) => { const keep = o.querySelector(`#${c.id}`); if (keep) c.replaceWith(keep); });
      o.replaceWith(n);
    });
  }
  let lastRate = "";
  const head = (title, text, button = "") => `<div class="head"><div><h1>${esc(title)}</h1>${text ? `<p>${text}</p>` : ""}</div>${button}</div>`;
  const empty = (text) => `<div class="empty">${text}</div>`;

  // ---------- overview
  async function overview() {
    const [s, ms, rate] = await Promise.all([api("/status"), api("/machines"), api("/rate?hours=168")]);
    const trouble = ms.filter((m) => m.status === "quiet" || m.status === "offline" || m.problem);
    const alerts = trouble.map((m) => `<div class="alert">${F.chip(m.status)}<span class="msg"><b>${esc(m.name)}</b> ${m.status !== "offline" && m.problem
      ? `reports: ${esc(m.problem)}.` : m.status === "quiet"
      ? `has not sent games for ${esc(F.ago(m.last_upload).replace(" ago", ""))} while it says it is working.`
      : `has not been in contact since ${esc(F.ago(m.last_seen))}.`}</span><a class="btn small" href="#machines">View</a></div>`).join("");
    const run = s.run;
    const disk = s.disk ? `<div class="meter-row"><span>Farm disk</span><span class="num muted">${F.bytes(s.disk.used)} of ${F.bytes(s.disk.total)}</span></div>
      <div class="meter"><div class="fill" style="width:${(100 * s.disk.used / s.disk.total).toFixed(1)}%"></div></div>` : "";
    patch(app, `${alerts}
      <dl class="stats">
        <div class="stat"><dt>Positions per hour</dt><dd class="num">${F.short(s.positions_last_hour)}</dd><div class="sub">${s.machines.working} of ${s.machines.total} machines working</div></div>
        <div class="stat"><dt>Today</dt><dd class="num">${F.short(s.positions_today)}</dd><div class="sub">since midnight</div></div>
        <div class="stat"><dt>Current run</dt><dd class="num">${run ? F.short(run.positions) : "—"}</dd><div class="sub">${run ? `${esc(run.name)}, ${F.short(run.games)} games` : "no run yet"}</div></div>
        <div class="stat"><dt>Machines</dt><dd class="num">${s.machines.total}</dd><div class="sub">${s.machines.quiet + s.machines.offline ? `${s.machines.quiet} quiet, ${s.machines.offline} offline` : "all in contact"}</div></div>
      </dl>
      <div class="grid g-main">
        <section class="card"><div class="card-head"><h2>Positions per hour, last 7 days</h2><span class="muted">all machines</span></div><div class="chart" id="rate"></div></section>
        <div class="stack">
          <section class="card"><div class="card-head"><h2>Current run</h2><a class="muted small" href="#runs">All runs</a></div>
            ${run ? `<dl class="kv"><dt>Run</dt><dd><b>${esc(run.name)}</b> ${F.chip(run.state === "active" ? "active" : "paused")}</dd>
              <dt>Net</dt><dd>${esc(run.net || "—")}</dd><dt>Engine</dt><dd>IronRook ${esc(run.engine)}</dd>
              <dt>Search</dt><dd>${F.num(run.nodes)} nodes a move</dd><dt>Games</dt><dd class="num">${F.num(run.games)}</dd></dl>`
              : empty(`No run yet. <a href="#runs">Start one</a>.`)}
          </section>
          <section class="card"><div class="card-head"><h2>Storage</h2><a class="muted small" href="#backups">Data</a></div>${disk || empty("Disk use not available.")}</section>
        </div>
      </div>
      <section class="card" style="margin-top:1rem"><div class="card-head"><h2>Machines</h2><a class="muted small" href="#machines">All ${ms.length}</a></div>
        ${machineTable(ms.slice().sort((a, b) => b.positions_last_hour - a.positions_last_hour).slice(0, 6), false)}</section>`);
    const host = document.getElementById("rate"), key = JSON.stringify(rate);
    if (key === lastRate && host.firstChild) return;
    lastRate = key;
    const pts = rate.map((r) => ({ x: new Date(r.t * 1000), y: r.positions }));
    const ticks = pts.filter((p) => p.x.getHours() === 0).map((p) => ({ t: p.x, label: p.x.toLocaleDateString("en", { weekday: "short", day: "numeric" }) }));
    F.lineChart(document.getElementById("rate"), pts, {
      height: 300, title: "Positions per hour over the last 7 days", xTicks: ticks,
      xTip: (x) => x.toLocaleString("en", { weekday: "short", hour: "2-digit", minute: "2-digit" }),
      yTip: (y) => `${F.num(y)} positions`,
    });
  }

  function machineTable(ms, full) {
    if (!ms.length) return empty(`No machines yet. <a href="#keys">Make a key</a> for the first one.`);
    const top = Math.max(1, ...ms.map((m) => m.positions_last_hour));
    const rows = ms.map((m) => {
      const label = m.status === "idle" && m.why_idle ? `Idle: ${m.why_idle}` : m.status === "paused" ? "Paused by you" : null;
      const rate = m.positions_last_hour ? `<div class="mbar"><span>${F.short(m.positions_last_hour)}</span><div class="track"><div class="fill" style="width:${(100 * m.positions_last_hour / top).toFixed(0)}%"></div></div></div>` : `<div class="mbar"><span>—</span></div>`;
      const cpu = `${esc(m.cpu || "")}${full ? ` · ${esc(m.os)}` : ""}`;
      return `<tr><td>${esc(m.name)}<span class="sub">${cpu}</span></td><td>${F.chip(m.status, label)}</td>
        ${full ? `<td class="num hide-sm">${m.threads} of ${m.threads_total}</td><td class="hide-sm">${esc(m.limits?.hours === "any" || !m.limits?.hours ? "Any time" : m.limits.hours)}</td><td class="hide-sm">${esc(m.build || "—")}</td>` : ""}
        <td class="r">${rate}</td><td class="r hide-sm">${F.short(m.positions_today)}</td><td class="r hide-sm">${esc(F.ago(m.last_upload))}</td>
        ${full ? `<td class="acts">${m.limits_changing ? `<span class="muted small">Changing…</span> ` : ""}${m.limits?.remote ? `<button class="btn quiet small" data-limits="${m.id}">Limits</button> ` : ""}<button class="btn quiet small" data-machine="${m.id}" data-act="${m.paused_by_owner ? "resume" : "pause"}">${m.paused_by_owner ? "Resume" : "Pause"}</button></td>` : ""}</tr>`;
    }).join("");
    return `<div class="table-wrap"><table><thead><tr><th>Machine</th><th>Status</th>
      ${full ? `<th class="hide-sm">Threads</th><th class="hide-sm">Hours</th><th class="hide-sm">Build</th>` : ""}
      <th class="r">Positions / hour</th><th class="r hide-sm">Today</th><th class="r hide-sm">Last sent</th>${full ? "<th></th>" : ""}</tr></thead><tbody>${rows}</tbody></table></div>`;
  }

  // ---------- machines
  async function machines() {
    const ms = await api("/machines");
    patch(app, head("Machines", "Each machine's owner sets its limits; the farm never uses more threads or hours than they allow. A machine set to <code>ironfarm limit --remote allow</code> can also be changed here.", `<a class="btn primary" href="#keys">Add a machine</a>`)
      + `<section class="card">${machineTable(ms, true)}</section>
      <p class="muted small" style="margin-top:.8rem">Quiet: says it is working but sent nothing for 30 minutes. Offline: no contact for 10 minutes. Pause stops that machine after its current games.</p>`);
    app.querySelectorAll("[data-limits]").forEach((b) => (b.onclick = () => limitsDialog(ms.find((m) => m.id === +b.dataset.limits))));
    app.querySelectorAll("[data-machine]").forEach((b) => (b.onclick = async () => {
      b.disabled = true;
      await api(`/machines/${b.dataset.machine}/${b.dataset.act}`, { json: {} });
      refresh(false);
    }));
  }

  // The limits of a machine whose owner allows it. Outside the page's own part,
  // so the refresh every 10 s leaves what is typed alone.
  function limitsDialog(m) {
    const [from, to] = m.limits.hours && m.limits.hours !== "any" ? m.limits.hours.split("-") : ["", ""];
    const d = document.createElement("dialog");
    d.className = "panel";
    d.setAttribute("aria-labelledby", "lim-title");
    d.innerHTML = `<form><h2 id="lim-title">Limits of ${esc(m.name)}</h2>
      <label class="field"><span>Threads</span><input name="threads" type="number" min="1" max="${m.threads_total}" value="${m.limits.threads || m.threads_total}" required><div class="hint">This machine has ${m.threads_total}.</div></label>
      <label class="field"><span>Hours</span><select name="when"><option value="any">Any time</option><option value="hours" ${from ? "selected" : ""}>Only between</option></select></label>
      <div class="form-grid" data-hours ${from ? "" : "hidden"}><label class="field"><span>From</span><input name="from" type="time" value="${esc(from || "22:00")}"></label><label class="field"><span>To</span><input name="to" type="time" value="${esc(to || "08:00")}"></label></div>
      <label class="field"><span>On battery</span><select name="battery"><option value="pause">Pause</option><option value="run" ${m.limits.on_battery === "run" ? "selected" : ""}>Keep working</option></select></label>
      <div class="hint">The machine takes this over within a minute or two, finishing its games first. The hours are in its own time zone.</div>
      <div class="btn-row"><button class="btn primary">Save</button><button class="btn quiet" type="button" data-close>Cancel</button><span class="error"></span></div></form>`;
    document.body.append(d);
    const f = d.querySelector("form");
    f.when.onchange = () => (d.querySelector("[data-hours]").hidden = f.when.value !== "hours");
    d.querySelector("[data-close]").onclick = () => d.close();
    d.onclose = () => d.remove();
    f.onsubmit = async (e) => {
      e.preventDefault();
      const hours = f.when.value === "hours" ? `${f.from.value}-${f.to.value}` : "any";
      try { await api(`/machines/${m.id}/limits`, { json: { threads: +f.threads.value, hours, on_battery: f.battery.value } }); d.close(); refresh(false); }
      catch (err) { d.querySelector(".error").textContent = err.message; }
    };
    d.showModal();
  }

  // ---------- runs and files
  async function runs() {
    const [rs, files, gh] = await Promise.all([api("/runs"), api("/files"), api("/github").catch((e) => ({ error: e.message, releases: [], nets: [] }))]);
    lastRun = rs[0];
    const rows = rs.map((r) => `<tr><td><b>${esc(r.name)}</b><span class="sub">${F.num(r.nodes)} nodes${r.options ? ` · ${esc(r.options)}` : ""}</span></td>
      <td>${F.chip(r.state)}${r.note ? `<span class="sub">${esc(r.note)}</span>` : ""}</td><td>${esc(r.net)}</td><td>${esc(r.engine)}</td><td class="r">${F.short(r.positions)}</td><td class="r">${F.short(r.games)}</td>
      <td class="hide-sm">${F.date(r.created)}${r.ended ? ` – ${F.date(r.ended)}` : " →"}</td><td class="r">${r.machines}</td>
      <td>${r.state === "active" ? `<button class="btn quiet small" data-run="${esc(r.name)}" data-act="pause">Pause</button>` : r.state === "paused" ? `<button class="btn quiet small" data-run="${esc(r.name)}" data-act="resume">Resume</button>` : ""}</td></tr>`).join("");
    const fileRows = files.map((f) => `<tr><td>${esc(f.name)}</td><td>${esc(f.kind)}</td><td>${esc(f.platform || "—")}</td><td>${esc(f.version || "—")}</td>
      <td class="r">${F.bytes(f.bytes)}</td><td class="mono hide-sm">${esc(f.sha256.slice(0, 12))}</td><td class="hide-sm">${F.date(f.added)}</td></tr>`).join("");
    app.innerHTML = head("Runs", "A run is one datagen setting on one net. Every machine on the farm works on the current run (to add one: Machines → Add a machine); they switch to a new run after their current games, and the old run's data stays.",
      `<button class="btn primary" id="new-run-btn">New run</button>`) + `
      <section class="panel" id="new-run" hidden style="margin-bottom:1rem">
        <div class="card-head" style="display:flex;justify-content:space-between;margin-bottom:.8rem"><h2>New run</h2><button class="btn quiet" type="button" id="new-run-cancel">Cancel</button></div>
        ${gh.error ? `<p class="error">Could not read IronRook's releases from GitHub: ${esc(gh.error)}</p>` : `
        <form id="run-form"><div class="form-grid">
          <label class="field"><span>Name</span><input name="name" required pattern="[A-Za-z0-9_-]+" placeholder="gen18"></label>
          <label class="field"><span>IronRook release</span><select name="engine">${gh.releases.map((r) => `<option value="${esc(r.tag)}">${esc(r.tag)} (${esc(r.platforms.join(", "))})</option>`).join("")}</select><div class="hint">Its builds for each kind of machine come from GitHub.</div></label>
          <label class="field"><span>Net</span><select name="net">${gh.nets.map((n) => `<option value="${esc(n.name)}">${esc(n.name)} (${F.bytes(n.bytes)})</option>`).join("")}</select><div class="hint">From IronRook's nets release.</div></label>
          <label class="field"><span>Nodes per move</span><input name="nodes" value="${lastRun ? lastRun.nodes : 5000}" inputmode="numeric" pattern="[0-9]+"></label>
        </div>
        <label class="field"><span>Other datagen options</span><input name="options" class="mono" value="${esc(lastRun ? lastRun.options : "unique_starts=1")}"><div class="hint">Passed to <code>ironrook datagen</code> as they are.</div></label>
        <div class="btn-row"><button class="btn primary">Start run</button><span class="error" id="run-err"></span></div>
        <div class="hint">The farm downloads the builds and the net, measures the bench, then switches every machine over (shown as Preparing until then).</div></form>`}
      </section>
      <section class="card">${rs.length ? `<div class="table-wrap"><table><thead><tr><th>Run</th><th>Status</th><th>Net</th><th>Engine</th><th class="r">Positions</th><th class="r">Games</th><th class="hide-sm">Dates</th><th class="r">Machines</th><th></th></tr></thead><tbody>${rows}</tbody></table></div>` : empty("No runs yet.")}</section>
      <div class="head" style="margin-top:2rem"><div><h1 style="font-size:1.25rem">Builds and nets in use</h1><p>From IronRook's GitHub releases. Machines download them from GitHub (the farm keeps a copy) and check every checksum.</p></div></div>
      <section class="card">${files.length ? `<div class="table-wrap"><table><thead><tr><th>Name</th><th>Kind</th><th>Platform</th><th>Version</th><th class="r">Size</th><th class="hide-sm">Checksum</th><th class="hide-sm">Added</th></tr></thead><tbody>${fileRows}</tbody></table></div>` : empty("Nothing uploaded yet.")}
        <details style="margin-top:1rem"><summary class="muted small" style="cursor:pointer">Upload a custom build or net (for experiments)</summary>
        <form id="file-form" style="margin-top:1rem"><div class="form-grid">
          <label class="field"><span>File</span><input type="file" name="file" required></label>
          <label class="field"><span>Kind</span><select name="kind"><option value="net">Net</option><option value="engine">IronRook build</option></select></label>
          <label class="field" data-engine hidden><span>Platform</span><select name="platform"><option>linux-avx512</option><option>linux-avx2</option><option>linux-arm64</option><option>windows-avx2</option><option>macos-arm64</option></select></label>
          <label class="field" data-engine hidden><span>Version</span><input name="version" placeholder="1.3.0"></label>
        </div><div class="btn-row"><button class="btn">Upload</button><span class="muted small" id="file-msg"></span></div></form></details>
      </section>`;
    const panel = document.getElementById("new-run");
    document.getElementById("new-run-btn").onclick = () => (panel.hidden = false);
    document.getElementById("new-run-cancel").onclick = () => (panel.hidden = true);
    const rf = document.getElementById("run-form");
    if (rf) rf.onsubmit = async (e) => {
      e.preventDefault();
      const d = Object.fromEntries(new FormData(rf));
      try { await api("/runs", { json: { name: d.name, net: d.net, engine: d.engine, nodes: +d.nodes, options: d.options } }); refresh(false); }
      catch (err) { document.getElementById("run-err").textContent = err.message; }
    };
    app.querySelectorAll("[data-run]").forEach((b) => (b.onclick = async () => { await api(`/runs/${encodeURIComponent(b.dataset.run)}/${b.dataset.act}`, { json: {} }); refresh(false); }));
    const ff = document.getElementById("file-form");
    ff.kind.onchange = () => ff.querySelectorAll("[data-engine]").forEach((x) => (x.hidden = ff.kind.value !== "engine"));
    ff.onsubmit = async (e) => {
      e.preventDefault();
      const file = ff.file.files[0], msg = document.getElementById("file-msg");
      const q = new URLSearchParams({ kind: ff.kind.value, name: file.name.replace(/\.[^.]+$/, "") });
      if (ff.kind.value === "engine") { q.set("platform", ff.platform.value); q.set("version", ff.version.value); }
      msg.textContent = `Uploading ${F.bytes(file.size)}…`;
      try { const v = await api(`/files?${q}`, { body: file }); msg.textContent = `Uploaded (sha256 ${v.sha256.slice(0, 12)}).`; setTimeout(() => refresh(false), 800); }
      catch (err) { msg.textContent = err.message; }
    };
  }

  // ---------- keys
  async function keys() {
    const ks = await api("/keys");
    const rows = ks.map((k) => `<tr><td>${esc(k.name)}</td><td>${k.machines ? esc(k.machines) : `<span class="muted">not joined yet</span>`}</td>
      <td class="hide-sm">${k.may_test ? "Datagen, timed tests" : "Datagen"}</td><td class="hide-sm">${F.date(k.created)}</td><td>${esc(F.ago(k.last_seen))}</td>
      <td>${k.revoked ? `<span class="muted">Revoked</span>${k.machines ? "" : ` <button class="btn danger small" data-delete="${esc(k.name)}">Delete</button>`}` : `<button class="btn danger small" data-revoke="${esc(k.name)}">Revoke</button>`}</td></tr>`).join("");
    app.innerHTML = head("Keys", "A machine joins with a key. Without one the program does nothing; a revoked key stops its machines at their next contact (their data stays).",
      `<button class="btn primary" id="new-key-btn">New key</button>`) + `
      <section class="panel" id="new-key" hidden style="margin-bottom:1rem">
        <form id="key-form"><div class="form-grid">
          <label class="field"><span>Name</span><input name="name" required maxlength="64" placeholder="desktop-5"><div class="hint">Usually the machine's name. One key can serve several machines.</div></label>
          <label class="field"><span>May also run</span><label class="radio" style="margin-top:.4rem"><input type="checkbox" name="tests"> Timed test games (machines with steady speed)</label></label>
        </div><div class="btn-row"><button class="btn primary">Make key</button><button class="btn quiet" type="button" id="key-cancel">Cancel</button><span class="error" id="key-err"></span></div></form>
        <div id="key-out"></div>
      </section>
      <section class="card">${ks.length ? `<div class="table-wrap"><table><thead><tr><th>Key</th><th>Machines</th><th class="hide-sm">May run</th><th class="hide-sm">Created</th><th>Last contact</th><th></th></tr></thead><tbody>${rows}</tbody></table></div>` : empty("No keys yet.")}</section>`;
    const panel = document.getElementById("new-key");
    document.getElementById("new-key-btn").onclick = () => (panel.hidden = false);
    document.getElementById("key-cancel").onclick = () => (panel.hidden = true);
    const kf = document.getElementById("key-form");
    kf.onsubmit = async (e) => {
      e.preventDefault();
      try {
        const v = await api("/keys", { json: { name: kf.name.value.trim(), tests: kf.tests.checked } });
        const line = (os) => `<div data-seg="os" data-val="${os}" ${os === "linux" ? "" : "hidden"}><div class="cmd"><code>${esc(v.install[os])}</code><button class="btn small copy" type="button">Copy</button></div></div>`;
        document.getElementById("key-out").innerHTML = `<hr style="border:0;border-top:1px solid var(--line);margin:1rem 0">
          <h2 style="margin-bottom:.4rem">Key for “${esc(v.name)}”</h2><p class="muted small" style="margin:0 0 .8rem">Send the owner the line for their system. The key is shown only now.</p>
          <div class="seg" data-group="os"><button type="button" aria-pressed="true" data-val="linux">Linux</button><button type="button" aria-pressed="false" data-val="windows">Windows</button><button type="button" aria-pressed="false" data-val="macos">macOS</button><button type="button" aria-pressed="false" data-val="docker">Docker</button></div>
          ${["linux", "windows", "macos", "docker"].map(line).join("")}<div class="hint">Run it on the machine (on a server, over SSH). It installs IronFarm, joins and starts it with the computer; within a minute the machine shows on the Machines page and starts on the current run. One key can serve several machines.</div>`;
        kf.hidden = true;
      } catch (err) { document.getElementById("key-err").textContent = err.message; }
    };
    for (const [what, label] of [["revoke", "Revoke"], ["delete", "Delete"]]) {
      app.querySelectorAll(`[data-${what}]`).forEach((b) => (b.onclick = async () => {
        if (b.dataset.confirm !== "1") { b.dataset.confirm = "1"; b.textContent = `Click again to ${what}`; setTimeout(() => { b.dataset.confirm = ""; b.textContent = label; }, 4000); return; }
        await api(`/keys/${encodeURIComponent(b.dataset[what])}/${what}`, { json: {} });
        refresh(false);
      }));
    }
  }

  // ---------- data: backups to Hugging Face, the disk, and deleting by hand
  async function backups() {
    const [b, d] = await Promise.all([api("/backups"), api("/data")]);
    const pct = b.disk ? (100 * b.disk.used) / b.disk.total : null;
    const last = b.runs[0];
    const repoLink = b.repo ? `<a href="https://huggingface.co/datasets/${esc(b.repo)}" target="_blank" rel="noopener">${esc(b.repo)}</a>` : "";
    const hf = !b.repo || !b.token
      ? `<p class="muted">Backups are off. To turn them on, put <code>hf_repo = "user/dataset"</code> in <code>ironfarm.toml</code> and <code>HF_TOKEN=…</code> in the server's <code>.env</code>, then restart the farm.</p>`
      : `<div class="kv">
          <div><span>Dataset</span><b>${repoLink}</b></div>
          <div><span>Schedule</span><b>Every night at ${esc(b.time)}</b></div>
          <div><span>Waiting</span><b class="num">${F.bytes(b.waiting)}</b></div>
          <div><span>Last backup</span><b>${last ? `${F.chip(last.ok ? "verified" : "bfailed", last.ok ? "Done" : "Failed")} <span class="muted small">${F.ago(last.at)}</span>` : `<span class="muted">Not yet</span>`}</b></div>
        </div>
        ${last ? `<p class="small ${last.ok ? "muted" : "error"}" style="margin:.6rem 0 0">${esc(last.summary)}</p>` : ""}
        <div class="btn-row"><button class="btn" id="backup-now" ${b.running ? "disabled" : ""}>${b.running ? "Backing up…" : "Back up now"}</button><span class="error" id="backup-err"></span></div>`;
    const totals = d.files.reduce((t, f) => ({ disk: t.disk + f.on_disk, verified: t.verified + f.verified, only: t.only + f.only_here }), { disk: 0, verified: 0, only: 0 });
    const acts = (f, i) => `${f.verified ? `<button class="btn small" data-free="${i}">Free ${F.bytes(f.verified)}</button>` : ""}${f.on_disk ? ` <button class="btn danger small" data-del="${i}">Delete</button>` : ""}`;
    const fileRows = d.files.map((f, i) => `<tr data-i="${i}">
        <td><b>${esc(f.run)}</b>${f.run_state === "active" ? ` <span class="muted small">current</span>` : ""}<span class="who">${esc(f.machine)}</span><div class="only-sm actions">${acts(f, i)}</div></td>
        <td class="r num">${F.bytes(f.on_disk)}</td>
        <td class="r num hide-sm">${f.verified ? F.bytes(f.verified) : `<span class="muted">–</span>`}${f.hf_prefix ? `<span class="sub">${esc(f.hf_prefix)}-p…</span>` : ""}</td>
        <td class="r num">${f.only_here ? F.bytes(f.only_here) : `<span class="muted">–</span>`}</td>
        <td class="hide-sm muted small">${F.ago(f.last_upload)}${f.lost ? `<span class="sub error">${F.bytes(f.lost)} deleted unbacked</span>` : ""}</td>
        <td class="r actions hide-sm">${acts(f, i)}</td></tr>`).join("");
    const cachedRows = d.cached.filter((c) => c.on_disk).map((c) => `<tr>
        <td><b>${esc(c.name)}</b><span class="who">${esc(c.kind === "engine" ? `${c.version} · ${c.platform}` : "net")}</span></td>
        <td class="r num">${F.bytes(c.bytes)}</td>
        <td class="hide-sm">${c.github ? "GitHub" : "Uploaded"}</td>
        <td>${c.in_use ? F.chip("active", "In use") : `<span class="muted small">Not in use</span>`}</td>
        <td class="r"><button class="btn small" data-drop="${esc(c.sha256)}" data-name="${esc(c.name)}" data-github="${c.github ? 1 : ""}" ${c.in_use && !c.github ? "disabled" : ""}>Remove copy</button></td></tr>`).join("");
    const history = b.runs.map((r) => `<tr><td class="muted small">${F.date(r.at)} ${F.clock(r.at)}</td><td>${F.chip(r.ok ? "verified" : "bfailed", r.ok ? "Done" : "Failed")}</td><td class="small">${esc(r.summary)}</td><td class="hide-sm muted small">${esc(r.reason)}</td></tr>`).join("");

    app.innerHTML = head("Data", "Every machine's games, their nightly backup to Hugging Face, and the farm's disk.") + `<div class="stack">
      <div class="grid g2">
        <section class="card"><div class="card-head"><h2>Hugging Face backup</h2>${b.repo && b.token ? F.chip(b.running ? "active" : "working", b.running ? "Running" : "On") : F.chip("paused", "Off")}</div>${hf}</section>
        <section class="card"><div class="card-head"><h2>Farm disk</h2></div>${pct !== null ? `<div class="meter-row"><span>Used</span><span class="num muted">${F.bytes(b.disk.used)} of ${F.bytes(b.disk.total)} · ${pct.toFixed(0)}%</span></div>
          <div class="meter"><div class="fill" style="width:${pct.toFixed(1)}%"></div></div>` : empty("Not available.")}
          <div class="kv" style="margin-top:.9rem">
            <div><span>Game files</span><b class="num">${F.bytes(totals.disk)}</b></div>
            <div><span>Already on Hugging Face</span><b class="num">${F.bytes(totals.verified)}</b></div>
            <div><span>Only on this farm</span><b class="num">${F.bytes(totals.only)}</b></div>
          </div>
          <p class="muted small" style="margin:.8rem 0 0">Nothing is deleted while the disk is under ${b.free_at_percent}%. Above it, the farm frees the oldest games already verified on Hugging Face, and tells you. Everything else is deleted here, by you.</p></section>
      </div>
      <section class="card"><div class="card-head"><h2>Game files</h2><span class="muted small">one per machine and run</span></div>
        ${d.files.length ? `<div class="table-wrap"><table><thead><tr><th>Run · machine</th><th class="r">On disk</th><th class="r hide-sm">On Hugging Face</th><th class="r">Only here</th><th class="hide-sm">Last upload</th><th class="hide-sm"></th></tr></thead><tbody>${fileRows}</tbody></table></div>
        <p class="muted small" style="margin:.8rem 0 0"><b>Free</b> removes only games already verified on Hugging Face. <b>Delete</b> removes the machine's whole file for that run; if part of it is not on Hugging Face you type the run's name first. The machine keeps playing either way.</p>` : empty("No games yet.")}</section>
      <section class="card"><div class="card-head"><h2>Builds and nets kept here</h2></div>
        ${cachedRows ? `<div class="table-wrap"><table><thead><tr><th>File</th><th class="r">Size</th><th class="hide-sm">From</th><th>Use</th><th></th></tr></thead><tbody>${cachedRows}</tbody></table></div>
        <p class="muted small" style="margin:.8rem 0 0">Copies of GitHub files come back by themselves when a machine needs them.</p>` : empty("None.")}</section>
      <section class="card"><div class="card-head"><h2>Backup history</h2></div>
        ${history ? `<div class="table-wrap"><table><tbody>${history}</tbody></table></div>` : empty("No backups yet.")}</section></div>`;

    const bn = document.getElementById("backup-now");
    if (bn) bn.onclick = async () => {
      bn.disabled = true; bn.textContent = "Backing up…";
      try { await api("/backups/run", { json: {} }); setTimeout(() => refresh(false), 4000); }
      catch (e) { document.getElementById("backup-err").textContent = e.message; bn.disabled = false; bn.textContent = "Back up now"; }
    };
    const fail = (cell, e) => { cell.querySelector(".error")?.remove(); cell.insertAdjacentHTML("beforeend", `<span class="sub error">${esc(e.message)}</span>`); };
    app.querySelectorAll("[data-free]").forEach((btn) => (btn.onclick = async () => {
      const f = d.files[+btn.dataset.free];
      btn.disabled = true;
      try { await api("/data/free", { json: { run: f.run, machine_id: f.machine_id } }); refresh(false); } catch (e) { btn.disabled = false; fail(btn.parentElement, e); }
    }));
    app.querySelectorAll("[data-del]").forEach((btn) => (btn.onclick = () => {
      const f = d.files[+btn.dataset.del], cell = btn.parentElement;
      const doDelete = async (confirm) => {
        try { await api("/data/delete", { json: { run: f.run, machine_id: f.machine_id, confirm } }); refresh(false); } catch (e) { fail(cell, e); }
      };
      if (f.only_here > 0) {
        cell.innerHTML = `<span class="sub error" style="margin-bottom:.35rem">${F.bytes(f.only_here)} of it is not on Hugging Face</span>
          <input class="confirm-input" placeholder="type ${esc(f.run)}" aria-label="Type the run's name to delete" autocomplete="off">
          <button class="btn danger small" data-go disabled>Delete</button> <button class="btn small" data-cancel>Cancel</button>`;
        const input = cell.querySelector("input"), go = cell.querySelector("[data-go]");
        input.oninput = () => (go.disabled = input.value !== f.run);
        input.focus();
        go.onclick = () => doDelete(input.value);
        cell.querySelector("[data-cancel]").onclick = () => refresh(false);
      } else if (btn.dataset.confirm !== "1") {
        btn.dataset.confirm = "1"; btn.textContent = "Click again to delete";
        setTimeout(() => { if (btn.isConnected) { btn.dataset.confirm = ""; btn.textContent = "Delete"; } }, 4000);
      } else doDelete("");
    }));
    app.querySelectorAll("[data-drop]").forEach((btn) => (btn.onclick = async () => {
      if (!btn.dataset.github && btn.dataset.confirm !== "1") {
        btn.dataset.confirm = "1"; btn.textContent = "Not on GitHub: click again";
        setTimeout(() => { if (btn.isConnected) { btn.dataset.confirm = ""; btn.textContent = "Remove copy"; } }, 4000);
        return;
      }
      try { await api(`/files/${btn.dataset.drop}/drop`, { json: { confirm: btn.dataset.github ? "" : btn.dataset.name } }); refresh(false); } catch (e) { fail(btn.parentElement, e); }
    }));
    if (b.running) { clearTimeout(backups.poll); backups.poll = setTimeout(() => page === "backups" && refresh(false), 15000); }
  }

  // ---------- settings (theme, notifications, account)
  const b64ToBytes = (b64) => { const s = atob(b64.replace(/-/g, "+").replace(/_/g, "/") + "===".slice((b64.length + 3) % 4)); return Uint8Array.from(s, (c) => c.charCodeAt(0)); };
  const isIOS = /iPhone|iPad|iPod/.test(navigator.userAgent) || (navigator.platform === "MacIntel" && navigator.maxTouchPoints > 1);
  const standalone = matchMedia("(display-mode: standalone)").matches || navigator.standalone === true;
  function deviceLabel() {
    const ua = navigator.userAgent;
    const what = /iPhone/.test(ua) ? "iPhone" : /iPad/.test(ua) || isIOS ? "iPad" : /Android/.test(ua) ? "Android phone" : /Windows/.test(ua) ? "Windows PC" : /Mac/.test(ua) ? "Mac" : "Linux PC";
    const browser = /Edg\//.test(ua) ? "Edge" : /Firefox\//.test(ua) ? "Firefox" : /Chrome\//.test(ua) ? "Chrome" : /Safari\//.test(ua) ? "Safari" : "browser";
    return `${what}, ${browser}`;
  }
  async function swReg() { return "serviceWorker" in navigator ? navigator.serviceWorker.register("/sw.js") : null; }

  async function settings() {
    const [s, devs] = await Promise.all([api("/status"), api("/push/devices").catch(() => [])]);
    const t = F.theme();
    const canPush = "serviceWorker" in navigator && "PushManager" in window && "Notification" in window;
    const reg = canPush ? await swReg() : null;
    const sub = reg ? await reg.pushManager.getSubscription() : null;
    const mine = sub && devs.find((d) => d.endpoint === sub.endpoint);
    const devRows = devs.map((d) => `<tr><td>${esc(d.label)}${sub && d.endpoint === sub.endpoint ? ` <span class="muted small">(this one)</span>` : ""}</td>
      <td class="hide-sm">${d.daily ? "Alerts + daily summary" : "Alerts only"}</td><td class="hide-sm">${F.date(d.created)}</td><td>${d.last_ok ? esc(F.ago(d.last_ok)) : `<span class="muted">nothing yet</span>`}</td>
      <td><button class="btn quiet small" data-unsub="${d.id}">Remove</button></td></tr>`).join("");
    let pushBody;
    if (!canPush && isIOS && !standalone) {
      pushBody = `<p class="muted">On iPhone, notifications work from the app on your Home Screen: tap <b>Share</b>, then <b>Add to Home Screen</b>, open IronFarm from there, and come back to this page.</p>`;
    } else if (!canPush) {
      pushBody = `<p class="muted">This browser cannot receive notifications.</p>`;
    } else if (Notification.permission === "denied") {
      pushBody = `<p class="muted">Notifications are blocked for this site in this browser's settings. Allow them there, then reload.</p>`;
    } else {
      pushBody = `<p class="muted small" style="margin:0 0 .8rem">Machines going quiet or offline (and coming back), the disk getting full, failed backups.</p>
        <label class="radio"><input type="checkbox" id="daily" ${!mine || mine.daily ? "checked" : ""}> Also a short summary every morning at 08:00</label>
        <div class="btn-row" style="margin-top:.6rem">${sub && mine ? `<button class="btn" id="push-off">Turn off for this device</button><button class="btn quiet" id="push-test">Send a test</button>`
          : `<button class="btn primary" id="push-on">Turn on for this device</button>`}<span class="muted small" id="push-msg" style="align-self:center"></span></div>`;
    }
    app.innerHTML = head("Settings", "") + `
      <div class="grid g2">
        <section class="card"><div class="card-head"><h2>Notifications</h2></div>${pushBody}
          ${devs.length ? `<div class="table-wrap" style="margin-top:1rem"><table><thead><tr><th>Device</th><th class="hide-sm">Gets</th><th class="hide-sm">Added</th><th>Last delivered</th><th></th></tr></thead><tbody>${devRows}</tbody></table></div>` : ""}</section>
        <section class="card"><div class="card-head"><h2>Theme</h2></div>
          <div class="seg" data-group="theme">${[["system", "Match system"], ["dark", "Dark"], ["light", "Light"]].map(([v, l]) => `<button type="button" aria-pressed="${t === v}" data-val="${v}">${l}</button>`).join("")}</div>
          <p class="muted small" style="margin:.4rem 0 0">Kept in this browser.${!standalone && !isIOS ? " Tip: install this dashboard as an app from your browser's menu." : ""}</p></section>
        <section class="card"><div class="card-head"><h2>This farm</h2></div>
          <dl class="kv"><dt>Server</dt><dd>IronFarm ${esc(s.version)}</dd><dt>Address</dt><dd class="mono">${esc(location.origin)}</dd><dt>Logged in as</dt><dd>${esc(me || "?")}</dd></dl>
          <div class="btn-row" style="margin-top:1rem"><button class="btn danger small" id="logout">Log out</button></div></section>
        <section class="card"><div class="card-head"><h2>Change password</h2></div>
          <form id="pw-form">
            <label class="field"><span>Current password</span><input name="current" type="password" autocomplete="current-password" required></label>
            <label class="field"><span>New password</span><input name="new" type="password" autocomplete="new-password" required minlength="10"></label>
            <label class="field"><span>New password again</span><input name="again" type="password" autocomplete="new-password" required></label>
            <div class="btn-row"><button class="btn">Change password</button><span class="muted small" id="pw-msg" style="align-self:center"></span></div></form></section>
      </div>`;
    app.querySelector('[data-group="theme"]').addEventListener("segchange", (e) => F.setTheme(e.detail));
    const msg = (t) => { const m = document.getElementById("push-msg"); if (m) m.textContent = t; };
    const on = document.getElementById("push-on");
    if (on) on.onclick = async () => {
      try {
        msg("Asking for permission…");
        if ((await Notification.requestPermission()) !== "granted") { msg("Not allowed."); return; }
        const { public_key } = await api("/push/key");
        const r = await swReg();
        const sb = (await r.pushManager.getSubscription()) || (await r.pushManager.subscribe({ userVisibleOnly: true, applicationServerKey: b64ToBytes(public_key) }));
        await api("/push/subscribe", { json: { ...sb.toJSON(), label: deviceLabel(), daily: document.getElementById("daily").checked } });
        await api("/push/test", { json: {} });
        refresh(false);
      } catch (err) { msg(err.message); }
    };
    const off = document.getElementById("push-off");
    if (off) off.onclick = async () => { await api("/push/unsubscribe", { json: { endpoint: sub.endpoint } }); await sub.unsubscribe(); refresh(false); };
    const test = document.getElementById("push-test");
    if (test) test.onclick = async () => { const v = await api("/push/test", { json: {} }); msg(v.sent ? `Sent to ${v.sent} device${v.sent > 1 ? "s" : ""}.` : "Nothing sent; check the device list."); };
    const daily = document.getElementById("daily");
    if (daily && sub && mine) daily.onchange = async () => { await api("/push/subscribe", { json: { ...sub.toJSON(), label: mine.label, daily: daily.checked } }); };
    app.querySelectorAll("[data-unsub]").forEach((b) => (b.onclick = async () => { await api("/push/unsubscribe", { json: { id: +b.dataset.unsub } }); refresh(false); }));
    document.getElementById("logout").onclick = async () => { await fetch("/api/auth/logout", { method: "POST", credentials: "same-origin" }); me = null; login("Logged out."); };
    const pf = document.getElementById("pw-form");
    pf.onsubmit = async (e) => {
      e.preventDefault();
      const m = document.getElementById("pw-msg");
      if (pf.new.value !== pf.again.value) { m.textContent = "The two new passwords differ."; return; }
      try { await api("/api/auth/password", { json: { current: pf.current.value, new: pf.new.value } }); m.textContent = "Changed."; pf.reset(); }
      catch (err) { m.textContent = err.message; }
    };
  }

  // A session cookie may still be valid: ask who we are, else show the login.
  (async () => {
    const r = await fetch("/api/auth/me", { headers: { "x-ironfarm": "1" }, credentials: "same-origin" });
    if (r.ok) { me = (await r.json()).username; start(); } else login();
  })();
})();
