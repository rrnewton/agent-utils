// The dashboard shell's staleness story (#3105
// farmd-tray-dashboard), driven in a fake DOM with a manual clock.
// The Rust suite proves the snapshot and the guards, but it can't
// see what a tab does after the server dies — which was exactly the
// bug: one green snapshot, then silence, forever. Each case here
// is a way the page can stop being current, and the assertion is
// always that the page says so in words.

"use strict";

const assert = require("node:assert/strict");
const fs = require("node:fs");
const path = require("node:path");
const test = require("node:test");
const vm = require("node:vm");

const SOURCE = fs.readFileSync(path.join(__dirname, "dashboard.js"), "utf8");

function page(generatedMs, source = "live") {
  return {
    ok: true,
    status: 200,
    text: async () =>
      `<header data-generated-ms="${generatedMs}" data-source="${source}">` +
      `<span class="dot green"></span><h1>farmd</h1>` +
      `<span class="summary">3 running, 5 queued</span></header>`,
  };
}

// A fetch that never settles until the script's own timeout aborts
// it, the way a wedged server behaves.
function hung(opts) {
  return new Promise((_, reject) => {
    opts.signal.addEventListener("abort", () => {
      const e = new Error("The user aborted a request.");
      e.name = "AbortError";
      reject(e);
    });
  });
}

function load(handler, hash = "#token=sekret", prepare = () => {}) {
  const env = {
    now: 1_797_000_000_000,
    calls: [],
    replaced: [],
    main: {
      innerHTML: "",
      children: [],
      replaceChildren(p) { this.children = [p]; this.innerHTML = ""; },
      get text() {
        return this.innerHTML || this.children.map((c) => c.textContent).join(" ");
      },
    },
    stale: { hidden: true, textContent: "" },
  };
  let nextId = 1;
  const timers = new Map();
  const add = (fn, ms, interval) => {
    const id = nextId++;
    timers.set(id, { at: env.now + ms, fn, interval: interval ? ms : 0 });
    return id;
  };
  env.advance = async (ms) => {
    const target = env.now + ms;
    for (;;) {
      let due = null;
      for (const [id, t] of timers) {
        if (t.at <= target && (!due || t.at < due.t.at)) due = { id, t };
      }
      if (!due) break;
      env.now = due.t.at;
      if (due.t.interval) due.t.at += due.t.interval;
      else timers.delete(due.id);
      due.t.fn();
      // Let the fetch promise chain settle before the next timer,
      // as a browser would between tasks.
      await new Promise((r) => setImmediate(r));
    }
    env.now = target;
    await new Promise((r) => setImmediate(r));
  };
  const context = vm.createContext({
    AbortController,
    URLSearchParams,
    Date: { now: () => env.now },
    document: {
      getElementById: (id) => (id === "stale" ? env.stale : env.main),
      createElement: () => ({ className: "", textContent: "" }),
    },
    location: { hash, pathname: "/", search: "" },
    history: { replaceState: (_s, _t, url) => env.replaced.push(url) },
    setTimeout: (fn, ms) => add(fn, ms, false),
    clearTimeout: (id) => timers.delete(id),
    setInterval: (fn, ms) => add(fn, ms, true),
    fetch: async (url, opts) => {
      env.calls.push({ url, opts });
      return handler(env, env.calls.length, opts);
    },
  });
  prepare(env.main);
  vm.runInContext(SOURCE, context);
  return env;
}

test("server connection ages and follows stale and failed dashboard polls", async () => {
  const indicator = { dataset: { connectionState: "connected" } };
  const lastPoll = { dataset: {} };
  const env = load((e) => {
    if (e.calls.at(-1).url === "/api/session") return { ok: true };
    const polls = e.calls.filter((c) => c.url === "/api/dashboard.html").length;
    if (polls === 2) return hung(e.calls.at(-1).opts);
    lastPoll.dataset.serverPollMs = String(e.now);
    return page(e.now);
  }, "#token=sekret", (main) => {
    main.querySelector = (selector) =>
      selector === "[data-connection-state]" ? indicator : lastPoll;
  });
  await env.advance(0);
  assert.equal(indicator.textContent, "Connected · Healthy");
  await env.advance(15000);
  assert.equal(indicator.textContent, "Reconnecting");
  assert.equal(indicator.dataset.displayState, "reconnecting");
  assert.equal(lastPoll.textContent, "15 seconds ago");
  await env.advance(30000);
  assert.equal(indicator.textContent, "Disconnected");
  assert.equal(lastPoll.textContent, "45 seconds ago");
  await env.advance(10000);
  assert.equal(indicator.textContent, "Connected · Healthy");
  assert.equal(lastPoll.textContent, "0 seconds ago");
});

test("a dead dashboard doesn't leave a green page saying nothing", async () => {
  const env = load((e, _n, opts) => {
    if (e.calls.at(-1).url === "/api/session") return { ok: true, status: 200, json: async () => ({ ok: true }) };
    if (e.calls.filter((c) => c.url === "/api/dashboard.html").length === 1) return page(e.now);
    throw new TypeError("Failed to fetch");
  });
  await env.advance(0);
  assert.match(env.main.text, /3 running, 5 queued/);
  assert.equal(env.stale.hidden, true);

  await env.advance(5000); // the next poll finds nothing listening
  assert.equal(env.stale.hidden, false);
  assert.match(env.stale.textContent, /Disconnected/);
  assert.match(env.stale.textContent, /generated 5 seconds ago; it isn't current/);
  assert.match(env.stale.textContent, /restarted on another port/);
  // The last snapshot stays, labelled rather than blanked.
  assert.match(env.main.text, /3 running, 5 queued/);

  await env.advance(120000); // age in words keeps moving through backoff
  assert.match(env.stale.textContent, /generated 2 minutes 5 seconds ago/);
  assert.match(env.stale.textContent, /Retrying automatically/);
});

test("a hung fetch goes stale on the timer, then gives up and recovers", async () => {
  const env = load((e, _n, opts) => {
    if (e.calls.at(-1).url === "/api/session") return { ok: true, status: 200, json: async () => ({ ok: true }) };
    if (e.calls.filter((c) => c.url === "/api/dashboard.html").length === 2) return hung(opts);
    return page(e.now);
  });
  await env.advance(0);
  assert.equal(env.stale.hidden, true);

  // The poll at five seconds hangs. Nothing about the fetch has
  // settled by sixteen, so only the independent timer can say this.
  await env.advance(16000);
  assert.equal(env.stale.hidden, false);
  assert.match(env.stale.textContent, /Stale — this snapshot is 16 seconds old/);
  assert.match(env.stale.textContent, /hasn't answered the latest poll yet/);

  await env.advance(30000); // the 40-second abort lands at 45
  assert.match(env.stale.textContent, /Disconnected — farmd didn't answer within 40 seconds/);

  await env.advance(10000); // the backed-off retry succeeds
  assert.equal(env.stale.hidden, true, env.stale.textContent);
  assert.equal(env.calls.filter((c) => c.url === "/api/dashboard.html").length, 3);
});

test("the age is the snapshot's, not the fetch's", async () => {
  // A busy backend's cache can hand back a snapshot generated a
  // minute ago in a fetch that just landed. Calling that fresh
  // would be the same lie with better timing.
  const env = load((e) => {
    if (e.calls.at(-1).url === "/api/session") return { ok: true, status: 200, json: async () => ({ ok: true }) };
    return page(e.now - 60000);
  });
  await env.advance(0);
  assert.equal(env.stale.hidden, false);
  assert.match(env.stale.textContent, /Stale — this snapshot is 1 minute old/);
});

test("a 500 names itself, and a 401 stops polling a refused token", async () => {
  const sick = load((e) => {
    if (e.calls.at(-1).url === "/api/session") return { ok: true, status: 200, json: async () => ({ ok: true }) };
    return e.calls.filter((c) => c.url === "/api/dashboard.html").length === 1
      ? page(e.now)
      : { ok: false, status: 500, text: async () => "{}" };
  });
  await sick.advance(0);
  await sick.advance(5000);
  assert.match(sick.stale.textContent, /Disconnected — farmd answered 500/);

  const env = load((e) => {
    if (e.calls.at(-1).url === "/api/session") return { ok: true, status: 200, json: async () => ({ ok: true }) };
    return e.calls.filter((c) => c.url === "/api/dashboard.html").length === 1
      ? page(e.now)
      : { ok: false, status: 401, text: async () => "{}" };
  });
  await env.advance(0);
  await env.advance(5000);
  assert.equal(env.stale.hidden, false);
  assert.match(env.stale.textContent, /session expired/);
  assert.match(env.stale.textContent, /farmd tray icon/);
  assert.doesNotMatch(env.stale.textContent, /Retrying/);
  assert.match(env.main.text, /3 running/, "the last snapshot stays, disowned");
  await env.advance(180000);
  assert.equal(env.calls.filter((c) => c.url === "/api/dashboard.html").length, 2, "a refused token can't start working");
  assert.match(env.stale.textContent, /generated 3 minutes 5 seconds ago/);
});

test("the token leaves the address bar, rides the header, and reload restores via session cookie", async () => {
  const env = load((e) => {
    if (e.calls.at(-1).url === "/api/session") return { ok: true, status: 200, json: async () => ({ ok: true }) };
    return page(e.now);
  });
  await env.advance(0);
  assert.deepEqual(env.replaced, ["/"]);
  const htmlCall = env.calls.find((c) => c.url === "/api/dashboard.html");
  assert.equal(htmlCall.opts.headers.Authorization, "Bearer sekret");
  assert.equal(htmlCall.opts.cache, "no-store");
  assert.ok(htmlCall.opts.signal, "every fetch carries the timeout signal");

  // Plain reload with valid HttpOnly cookie restores session transparently.
  const reloaded = load((e) => {
    if (e.calls.at(-1).url === "/api/session") {
      return { ok: true, status: 200, json: async () => ({ token: "restored-tok" }) };
    }
    return page(e.now);
  }, "");
  await reloaded.advance(0);
  assert.equal(reloaded.calls[0].url, "/api/session");
  assert.equal(reloaded.calls[1].url, "/api/dashboard.html");
  assert.equal(reloaded.calls[1].opts.headers.Authorization, "Bearer restored-tok");
  assert.match(reloaded.main.text, /3 running, 5 queued/);

  // Bare open with no cookie shows a plain, actionable tray-icon prompt.
  const bare = load(() => ({ ok: false, status: 401, json: async () => ({}) }), "");
  await bare.advance(60000);
  assert.equal(bare.calls.length, 1);
  assert.equal(bare.calls[0].url, "/api/session");
  assert.match(bare.main.text, /Open it again from the farmd tray icon/);
});

test("a fixture is old by design, but losing its server still says so", async () => {
  const env = load((e) => {
    if (e.calls.at(-1).url === "/api/session") return { ok: true, status: 200, json: async () => ({ ok: true }) };
    if (e.calls.filter((c) => c.url === "/api/dashboard.html").length === 1) return page(e.now - 3 * 3600000, "fixture");
    throw new TypeError("Failed to fetch");
  });
  await env.advance(0);
  assert.equal(env.stale.hidden, true, "the fixture banner already owns its age");
  await env.advance(5000);
  assert.equal(env.stale.hidden, false);
  assert.match(env.stale.textContent, /Disconnected/);
  assert.match(env.stale.textContent, /generated 3 hours ago/);
});

test("the first fetch hanging says it's waiting, then retries", async () => {
  const env = load((e, _n, opts) => {
    if (e.calls.at(-1).url === "/api/session") return { ok: true, status: 200, json: async () => ({ ok: true }) };
    return e.calls.filter((c) => c.url === "/api/dashboard.html").length === 1 ? hung(opts) : page(e.now);
  });
  await env.advance(10000);
  assert.match(env.main.text, /farmd hasn't answered yet/);
  await env.advance(30000); // abort at forty seconds
  assert.match(env.main.text, /didn't answer within 40 seconds/);
  await env.advance(10000); // backed-off retry
  assert.match(env.main.text, /3 running, 5 queued/);
  assert.equal(env.stale.hidden, true);
});

// Rows and controls with only what the jobs table code touches.
function jobsPage(jobs) {
  const body = { rows: [], appendChild(row) {
    this.rows = this.rows.filter((r) => r !== row).concat(row);
  } };
  body.rows = jobs.map((dataset) => ({ dataset, hidden: false, parentNode: body }));
  const heads = {};
  const buttons = ["cpu", "ram", "start", "state"].map((sort) => ({
    dataset: { sort },
    closest: (what) => what === "th" ? heads[sort] ||= {
      setAttribute(k, v) { this[k] = v; }, removeAttribute(k) { delete this[k]; },
    } : null,
  }));
  const select = { dataset: { jobFilter: "category" }, value: "", type: "select-one",
    options: [{ value: "" }, { value: "ci" }],
    appendChild(o) { this.options.push(o); } };
  const gpu = { dataset: { jobFilter: "gpu" }, type: "checkbox", checked: false };
  return { body, heads, buttons, select, gpu, find(query) {
    if (query === "tr[data-job]") return body.rows.slice();
    if (query === "[data-sort]") return buttons;
    if (query === "[data-job-filter]") return [select, gpu];
    return [];
  } };
}

test("jobs sort and filter, and a refresh keeps both", async () => {
  const jobs = () => [
    { id: "a", cpu: "2000", ram: "10", start: "5", state: "running", category: "ci", gpu: "0" },
    { id: "b", cpu: "", ram: "30", start: "", state: "queued", category: "training", gpu: "1" },
    { id: "c", cpu: "10000", ram: "20", start: "9", state: "running", category: "ci", gpu: "" },
  ].map((j) => ({ job: "", ...j }));
  const listeners = {};
  let table = jobsPage(jobs());
  const env = load((e) => {
    if (e.calls.at(-1).url === "/api/session") return { ok: true, status: 200, json: async () => ({ token: "sekret" }) };
    if (e.calls.at(-1).url !== "/api/dashboard.html") return { ok: false, status: 404 };
    table = jobsPage(jobs()); // every poll brings a fresh table
    return page(e.now);
  }, "#token=sekret", (main) => {
    main.addEventListener = (name, fn) => { (listeners[name] ||= []).push(fn); };
    main.querySelectorAll = (query) => table.find(query);
    main.querySelector = () => null;
  });
  const order = () => table.body.rows.filter((r) => !r.hidden).map((r) => r.dataset.id).join("");
  const sortBy = (key) => {
    const button = { dataset: { sort: key } };
    for (const fn of listeners.click) fn({ target: { closest: (what) => what === "button" ? button : null } });
  };
  const filter = (control) => { for (const fn of listeners.change) fn({ target: control }); };
  await env.advance(0);
  assert.equal(order(), "abc", "the server's order until somebody sorts");

  sortBy("cpu"); // as numbers, and a job without a figure goes last
  assert.equal(order(), "cab");
  assert.equal(table.heads.cpu["aria-sort"], "descending");
  sortBy("cpu");
  assert.equal(order(), "acb");
  assert.equal(table.heads.cpu["aria-sort"], "ascending");
  await env.advance(5000);
  assert.equal(order(), "acb", "a refresh keeps the order");

  sortBy("ram");
  assert.equal(order(), "bca");
  filter({ dataset: { jobFilter: "gpu" }, type: "checkbox", checked: true });
  assert.equal(order(), "b", "an unknown GPU need isn't a GPU job");
  filter({ dataset: { jobFilter: "gpu" }, type: "checkbox", checked: false });
  filter({ dataset: { jobFilter: "category" }, type: "select-one", value: "training" });
  await env.advance(5000);
  assert.equal(order(), "b", "a refresh keeps the filter");
  assert.equal(table.select.value, "training");
  assert.ok(table.select.options.some((o) => o.value === "training"),
    "a chosen value stays listed after its jobs have gone");
});

async function loadInstaller(state, respond = () => state) {
  const elements = new Map();
  const requests = [];
  const element = () => ({
    listeners: {},
    value: "",
    addEventListener(name, fn) { this.listeners[name] = fn; },
    replaceChildren() {},
    appendChild() {},
  });
  const context = vm.createContext({
    URLSearchParams,
    document: {
      getElementById(id) {
        if (!elements.has(id)) elements.set(id, element());
        return elements.get(id);
      },
      createElement: element,
    },
    location: { hash: "", pathname: "/" },
    history: { replaceState() {} },
    setInterval() {},
    fetch: async (url, opts) => {
      const payload = opts.body && JSON.parse(opts.body);
      requests.push({ url, payload });
      return { ok: true, json: async () => url === "/api/install.json" ? state : respond(url) };
    },
  });
  vm.runInContext(fs.readFileSync(path.join(__dirname, "install.js"), "utf8"), context);
  await new Promise((resolve) => setImmediate(resolve));
  return { elements, requests };
}

test("the finished installer displays the worker-aware connection summary", async () => {
  const { elements } = await loadInstaller({
    phase: "done",
    steps: [],
    health: {
      backend: { reachable: true },
      jobs: { by_state: { running: 0, queued: 0 } },
      workers: { fresh: 2, total: 4, running_reported: 4 },
      tray: { summary: "running 4 jobs, 2 of 4 workers online" },
    },
  });
  assert.equal(elements.get("outcome").textContent,
    "Connected to the farm: running 4 jobs, 2 of 4 workers online.");
});

test("the machine installer shows when no release key is pinned", async () => {
  const update_notice = "Automatic updates are off. Reinstall with a fresh farm portal connection code to pin a release key.";
  const { elements } = await loadInstaller({ phase: "done", steps: [], update_notice });
  assert.equal(elements.get("update-notice").hidden, false);
  assert.equal(elements.get("update-notice").textContent, update_notice);
});

test("Windows reinstall defaults to reuse and replans after changing the radio choice", async () => {
  const user = { server: "https://existing.example/farm-api/v1", server_key: "a".repeat(64) };
  const machine = { server: "127.0.0.1:7411", server_key: "" };
  const state = {
    phase: "setup", steps: [], install_scope: "machine", elevated: true,
    defaults: machine, machine_defaults: machine, user_defaults: user,
    existing_version: "0.65.0", per_user_existing: "0.65.0",
  };
  const { elements, requests } = await loadInstaller(state, () => ({ ...state, phase: "planned" }));
  const reuse = elements.get("connection-reuse");
  const replace = elements.get("connection-new");
  const fields = elements.get("connection-code-fields");
  const code = elements.get("f-connection-code");
  const choose = (radio) => {
    reuse.checked = radio === reuse;
    replace.checked = radio === replace;
    radio.listeners.change();
  };
  assert.equal(elements.get("connection-choice").hidden, false);
  assert.equal(reuse.checked, true);
  assert.equal(replace.checked, false);
  assert.equal(fields.hidden, true);
  assert.equal(code.disabled, true);
  assert.equal(elements.get("f-server").value, user.server);

  choose(replace);
  assert.equal(fields.hidden, false);
  assert.equal(code.disabled, false);
  const replacement = { server: "https://new.example/farm-api/v1", server_key: "b".repeat(64) };
  code.value = JSON.stringify(replacement);
  code.listeners.input();
  await elements.get("setup-form").listeners.submit({ preventDefault() {} });
  assert.equal(requests.at(-1).payload.connection_code, JSON.stringify(replacement));
  assert.equal(requests.at(-1).payload.client.server_key, replacement.server_key);

  choose(reuse);
  assert.equal(fields.hidden, true);
  assert.equal(code.value, "");
  await elements.get("apply").listeners.click();
  assert.deepEqual(requests.slice(-2).map(({ url }) => url), ["/api/plan", "/api/apply"]);
  assert.equal(requests.at(-2).payload.connection_code, undefined);
  assert.equal(requests.at(-2).payload.client.server, user.server);
  assert.equal(requests.at(-2).payload.client.server_key, user.server_key);
});

test("Windows shows the code box on a fresh connection or with an explicit code file", async () => {
  const defaults = { server: "127.0.0.1:7411", server_key: "" };
  const existing = { ...defaults, server_key: "a".repeat(64) };
  const state = { phase: "setup", steps: [], defaults, machine_defaults: defaults, existing_version: "0.65.0" };
  for (const props of [{ user_defaults: defaults }, { user_defaults: existing, code_from_file: true }]) {
    const { elements } = await loadInstaller({ ...state, ...props });
    assert.equal(elements.get("connection-choice").hidden, true);
    assert.equal(elements.get("connection-code-fields").hidden, false);
    assert.equal(elements.get("f-connection-code").disabled, false);
  }
});
