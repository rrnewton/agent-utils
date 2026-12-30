const assert = require("node:assert/strict");
const { readFileSync } = require("node:fs");
const { join } = require("node:path");
const { test } = require("node:test");
const { chromium } = require("playwright-core");

const html = readFileSync(join(__dirname, "fleet.html"), "utf8");
const now = Date.UTC(2026, 0, 1, 12);
const hour = 3600000;
const gib = 2 ** 30;
const load = {
  workers_online: 2, workers_working: 1, workers_idle: 1,
  cpu_millicores: 16000, cpu_allocated_millicores: 4000,
  memory_bytes: 32 * gib, memory_allocated_bytes: 8 * gib,
  gpu_workers: 1, gpu_workers_with_tflops: 1, gpu_tflops: 32, gpu_tflops_allocated: 32,
  jobs_running: 1, jobs_queued: 0,
};
const workers = [
  {
    id: "render-2", online: true, working: true, jobs_running: 1,
    labels: ["render"], cpu_millicores: 8000, memory_bytes: 16 * gib, gpu_memory_bytes: 8 * gib,
    last_seen_ms: now, budget_reason: "desktop-active", paused: true, pause_note: "Maintenance",
    oci_runtime: "podman-oci", data_tier: "approved-only",
    cached_images: ["a".repeat(64)], active_jobs: [{ id: "job-active", label: "Render task" }],
    self_report: {
      version: "0.70.0", update: { outcome: "current" }, release_key: true, disk_encrypted: "yes",
      cpu_model: "Sample CPU", physical_cores: 8, logical_threads: 16, x86_64_level: "x86-64-v3",
      total_ram_bytes: 32 * gib, gpu_model: "<sample GPU>", gpu_vram_bytes: 16 * gib,
      os_label: "Windows · WSL2", effective_mode: "light",
    },
  },
  {
    id: "legacy-1", online: false, labels: ["legacy"], last_seen_ms: now - hour,
    cpu_millicores: 2000, memory_bytes: 8 * gib, paused: false,
  },
];
const run = { median: 12000, p95: 18000, max: 18000 };
const tally = (jobs) => ({
  total: jobs.length, succeeded: jobs.filter((job) => job.state === "succeeded").length,
  failed: jobs.filter((job) => job.state === "failed").length,
  could_not_run: 0, cancelled: 0, aborted: 0, cpu_hours: 1, gpu_hours: 0, run_ms: run,
});
const recent = [
  { id: "job-1", label: "Build app", state: "succeeded", category: "build", profile: "build",
    finished_ms: now, run_ms: 12000, cpu_millicores: 2000, worker: "render-2" },
  { id: "job-2", label: "Build docs", state: "failed", category: "benchmark", profile: "build",
    finished_ms: now - 1000, run_ms: 18000, cpu_millicores: 1000, worker: "legacy-1" },
  ...Array.from({ length: 10 }, (_, i) => ({
    id: `job-p${i}`, label: `Package ${i}`, state: "succeeded", category: "build", profile: "build",
    finished_ms: now - 2000 - i, run_ms: 12000, cpu_millicores: 1000, worker: "render-2",
  })),
];

async function fixture(t, hash = "", viewport) {
  const browser = await chromium.launch({
    executablePath: process.env.FARMD_TEST_CHROMIUM || undefined,
  });
  t.after(() => browser.close());
  const page = await browser.newPage({ viewport });
  page.setDefaultTimeout(10000);
  const seen = [], errors = [];
  t.after(() => assert.deepEqual(errors, []));
  page.on("pageerror", (err) => errors.push(err.message));
  await page.route("http://fleet.test/**", async (route) => {
    const url = new URL(route.request().url());
    const query = url.searchParams;
    if (url.pathname === "/farm") return route.fulfill({ contentType: "text/html", body: html });
    seen.push(url.pathname + url.search);
    let json;
    switch (url.pathname) {
      case "/api/fleet/machines":
        json = { now_ms: now, machines: [
          { workers: ["legacy-1"], last_seen_ms: now - hour, samples: [], alarms: { silent: true } },
          { workers: ["render-2"], last_seen_ms: now, alarms: {},
            samples: [{ t_ms: now, foreground: 24, background: 38, memory: 30 }] },
        ] };
        break;
      case "/api/fleet/workers": {
        const search = query.get("search").toLowerCase();
        const filtered = workers.filter((w) => w.id.includes(search));
        json = { load, now_ms: now, workers: filtered, page: 1, pages: 1, page_size: 25,
          total: filtered.length, fleet_total: 2, waiting_for_approval: ["candidate"],
          stale: [workers[1]], alerts: [] };
        break;
      }
      case "/api/fleet/worker":
        json = workers.find((w) => w.id === query.get("id"));
        break;
      case "/api/fleet/load":
        json = { now_ms: now, window_hours: 6, sample_secs: 300,
          samples: [{ ...load, t_ms: now - 300000 }, { ...load, t_ms: now }] };
        break;
      case "/api/fleet/jobs": {
        const category = query.get("category");
        const jobs = recent.filter((job) => !category || job.category === category);
        const overall = tally(jobs);
        json = { now_ms: now, overall, timeline_step_ms: 300000,
          timeline: [{ t_ms: now - 300000, finished: overall.total, succeeded: overall.succeeded, cpu_hours: 1 }],
          categories: ["build", "benchmark"].map((name) => ({
            ...tally(recent.filter((job) => job.category === name)), category: name, running: 0, queued: 0,
          })),
          recent: jobs };
        break;
      }
    }
    if (!json) return route.fulfill({ status: 404, json: { error: "Missing" } });
    return route.fulfill({ json });
  });
  await page.goto("http://fleet.test/farm" + hash);
  return { page, seen };
}

test("Overview ranks fresh machines and opens keyboard-accessible details, including legacy workers", async (t) => {
  const { page } = await fixture(t, "", { width: 390, height: 820 });
  await page.getByRole("heading", { name: "Machines now" }).waitFor();
  const rows = page.locator("#machines tbody tr");
  await rows.first().getByRole("button", { name: "render-2" }).waitFor();
  assert.match(await rows.first().innerText(), /62%/);
  assert.match(await page.locator("#attention").innerText(), /candidate.*waiting for approval/i);
  const trigger = rows.first().getByRole("button", { name: "render-2" });
  await trigger.focus();
  await page.keyboard.press("Enter");
  const dialog = page.getByRole("dialog");
  await dialog.getByText("Sample CPU", { exact: true }).waitFor();
  const details = await dialog.innerText();
  for (const expected of ["<sample GPU>", "8 allotted / 16 hardware threads", "x86-64-v3", "Light",
    "Windows · WSL2", "Maintenance", "approved-only", "sha256:", "Render task"]) {
    assert.ok(details.includes(expected), expected);
  }
  await page.keyboard.press("Escape");
  await dialog.waitFor({ state: "hidden" });
  assert.equal(await trigger.evaluate((node) => document.activeElement === node), true);
  await rows.last().getByRole("button", { name: "legacy-1" }).click();
  await dialog.getByRole("heading", { name: "Hardware identity" }).waitFor();
  assert.match(await dialog.innerText(), /Unknown/);
  assert.equal(await page.evaluate(() => document.documentElement.scrollWidth <= innerWidth), true);
});

test("Worker search and job filters preserve the selected range across linkable views", async (t) => {
  const { page, seen } = await fixture(t, "#tab=workers&window=1h");
  await page.locator("#workers").getByRole("button", { name: "legacy-1" }).waitFor();
  assert.equal(await page.getByRole("button", { name: "Last hour" }).getAttribute("aria-pressed"), "true");
  assert.match(await page.locator("#stale").innerText(), /legacy-1/);
  await page.getByRole("searchbox", { name: "Find workers" }).fill("render");
  await page.locator("#workers").getByRole("button", { name: "legacy-1" }).waitFor({ state: "detached" });
  assert.equal(await page.locator("#workers tbody tr").count(), 1);
  const pager = new URLSearchParams(seen.find((url) => url.includes("search=render")).split("?")[1]);
  assert.equal(pager.get("page"), "1");
  assert.match(await page.locator("#now-tiles").innerText(), /16/);

  await page.getByRole("link", { name: "Jobs", exact: true }).click();
  await page.getByRole("heading", { name: "Unsuccessful jobs per 5 min" }).waitFor();
  assert.equal(new URL(page.url()).hash, "#tab=jobs&window=1h");
  await page.getByLabel("Result", { exact: true }).selectOption("failed");
  assert.match(await page.locator("#recent tbody").innerText(), /Build docs/);
  assert.doesNotMatch(await page.locator("#recent tbody").innerText(), /Build app/);
  await page.getByRole("searchbox", { name: "Find recent jobs" }).fill("render-2");
  await page.getByText("No recent jobs match your filters.").waitFor();
  await page.locator("#categories").getByRole("button", { name: "benchmark" }).click();
  await page.getByRole("heading", { name: "Recent jobs in benchmark" }).waitFor();
  assert.ok(seen.includes("/api/fleet/jobs?window=1h&category=benchmark"));

  await page.getByRole("link", { name: "History", exact: true }).click();
  await Promise.all([
    page.waitForResponse((reply) => reply.url().endsWith("/api/fleet/load?window=6h")),
    page.getByRole("button", { name: "Last 6 hours" }).click(),
  ]);
  await page.getByRole("heading", { name: "CPU capacity reserved (%)" }).waitFor();
  await page.getByRole("heading", { name: "render-2" }).waitFor();
  assert.equal(new URL(page.url()).hash, "#tab=history&window=6h&category=benchmark");
  assert.ok(seen.includes("/api/fleet/load?window=6h"));
  await page.goBack();
  await page.waitForFunction(() => document.querySelector('[data-window="1h"]').getAttribute("aria-pressed") === "true");
  assert.equal(await page.getByRole("link", { name: "History", exact: true }).getAttribute("aria-current"), "page");
});

test("Unknown hash choices fall back to Overview and the default range", async (t) => {
  const { page } = await fixture(t, "#tab=unknown&window=3m");
  await page.locator("#machines").getByRole("button", { name: "render-2" }).waitFor();
  assert.equal(await page.getByRole("link", { name: "Overview", exact: true }).getAttribute("aria-current"), "page");
  assert.equal(await page.getByRole("button", { name: "Last 24 hours" }).getAttribute("aria-pressed"), "true");
});

test("Recent jobs paginate after filtering and reset to the first page", async (t) => {
  const { page } = await fixture(t, "#tab=jobs&window=1h");
  await page.getByText("1–10 of 12 · page 1 of 2").waitFor();
  assert.equal(await page.locator("#recent tbody tr").count(), 10);
  await page.getByRole("button", { name: "Next jobs" }).click();
  await page.getByText("11–12 of 12 · page 2 of 2").waitFor();
  assert.equal(await page.locator("#recent tbody tr").count(), 2);
  await page.getByRole("searchbox", { name: "Find recent jobs" }).fill("docs");
  await page.locator("#recent-page-label").getByText("1–1 of 1 · page 1 of 1").waitFor();
  assert.equal(await page.locator("#recent tbody tr").count(), 1);
  assert.match(await page.locator("#recent tbody").innerText(), /Build docs.*benchmark/s);
  assert.equal(await page.getByRole("button", { name: "Next jobs" }).isDisabled(), true);
});
