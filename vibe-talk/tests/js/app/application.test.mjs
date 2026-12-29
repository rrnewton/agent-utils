// Tests for web/src/app/ on its own: the ordered boot built as the page build builds it and
// held directly, with fake mounts and start acts and no page around it (`#624
// voice-page-modularity`, step 17). Lands as vibe-talk/tests/js/app.test.mjs with Bundle A.
// Run with the other module suites: node --test tests/js/app.test.mjs (after npm ci --prefix contract).

import { test } from "node:test";
import assert from "node:assert/strict";

import { moduleForTests } from "../../../web/build.mjs";

/** The ordered boot (web/src/app). */
const APP = await moduleForTests("src/app/index.ts");

/** A fake mount/start world: every call recorded in `log`, in the order it happened. */
function fakeWorld() {
  const log = [];
  const mount = (name) => () => {
    log.push(`mount:${name}`);
    return { unmount: () => log.push(`unmount:${name}`) };
  };
  const start = (name) => () => log.push(`start:${name}`);
  return { log, mount, start };
}

test("`#624 voice-page-modularity`: mount and start run in the given order, and nothing is constructed early", () => {
  const { createApplication } = APP;
  const { log, mount, start } = fakeWorld();
  const app = createApplication({
    mounts: [mount("a"), mount("b"), mount("c")],
    starts: [start("token"), start("first-view"), start("deep-link")],
  });
  assert.deepStrictEqual(log, [], "creating the application mounted or started something");
  app.mount();
  assert.deepStrictEqual(log, ["mount:a", "mount:b", "mount:c"]);
  app.start();
  assert.deepStrictEqual(log, ["mount:a", "mount:b", "mount:c", "start:token", "start:first-view", "start:deep-link"]);
  // A second mount or start is a no-op: production calls each exactly once, and a stray
  // second call must not double-listen.
  app.mount();
  app.start();
  assert.deepStrictEqual(log, ["mount:a", "mount:b", "mount:c", "start:token", "start:first-view", "start:deep-link"]);
});

test("`#624 voice-page-modularity`: start before mount throws, and start after dispose runs nothing", () => {
  const { createApplication } = APP;
  const { log, mount, start } = fakeWorld();
  const app = createApplication({ mounts: [mount("a")], starts: [start("s")] });
  assert.throws(() => app.start(), /mounted before it is started/);
  app.mount();
  app.dispose();
  app.start();
  assert.deepStrictEqual(log, ["mount:a", "unmount:a"], "a disposed boot started");
});

test("`#624 voice-page-modularity`: dispose takes mounts down in reverse order, and twice is once", () => {
  const { createApplication } = APP;
  const { log, mount, start } = fakeWorld();
  const app = createApplication({
    mounts: [mount("a"), mount("b"), mount("c")],
    starts: [start("s")],
  });
  app.dispose(); // Before mount: nothing to take down, and not an error.
  app.mount();
  app.start();
  app.dispose();
  app.dispose();
  assert.deepStrictEqual(log, [
    "mount:a", "mount:b", "mount:c", "start:s",
    "unmount:c", "unmount:b", "unmount:a",
  ]);
});

test("`#624 voice-page-modularity`: two applications in one process share nothing", () => {
  const { createApplication } = APP;
  const one = fakeWorld();
  const two = fakeWorld();
  const first = createApplication({ mounts: [one.mount("a")], starts: [one.start("s")] });
  const second = createApplication({ mounts: [two.mount("a")], starts: [two.start("s")] });
  first.mount();
  first.start();
  first.dispose();
  assert.deepStrictEqual(one.log, ["mount:a", "start:s", "unmount:a"]);
  assert.deepStrictEqual(two.log, [], "disposing the first boot touched the second");
  second.mount();
  second.start();
  second.dispose();
  assert.deepStrictEqual(two.log, ["mount:a", "start:s", "unmount:a"]);
});

test("`#624 voice-page-modularity`: a mount that throws unwinds what mounted before it, in reverse", () => {
  const { createApplication } = APP;
  const { log, mount } = fakeWorld();
  const app = createApplication({
    mounts: [mount("a"), () => { throw new Error("boom"); }, mount("c")],
    starts: [],
  });
  assert.throws(() => app.mount(), /boom/);
  assert.deepStrictEqual(log, ["mount:a", "unmount:a"], "a failed boot left a listener behind");
  app.dispose(); // Already disposed by the failed mount: still idempotent.
  assert.deepStrictEqual(log, ["mount:a", "unmount:a"]);
});

test("`#624 voice-page-modularity`: one teardown throwing does not stop the rest, and the error is the first", () => {
  const { createApplication } = APP;
  const log = [];
  const failing = (name, message) => () => ({
    unmount: () => { log.push(`unmount:${name}`); if (message) throw new Error(message); },
  });
  const app = createApplication({ mounts: [failing("a"), failing("b", "b failed"), failing("c")], starts: [] });
  app.mount();
  assert.throws(() => app.dispose(), /b failed/);
  assert.deepStrictEqual(log, ["unmount:c", "unmount:b", "unmount:a"]);
  app.dispose(); // The error does not make a second dispose retry or rethrow.
  assert.deepStrictEqual(log, ["unmount:c", "unmount:b", "unmount:a"]);
});

test("`#624 voice-page-modularity`: tracking mounts in place collects them for a reverse-order dispose, and a late track after dispose comes down at once", () => {
  const { createApplication } = APP;
  const { log, mount, start } = fakeWorld();
  const app = createApplication({ mounts: [], starts: [start("s")] });
  app.track(mount("a")());
  app.track(mount("b")());
  app.start();
  app.dispose();
  app.track(mount("c")());
  assert.deepStrictEqual(log, ["mount:a", "mount:b", "start:s", "unmount:b", "unmount:a", "mount:c", "unmount:c"]);
});

test("`#2569 walk-boot-signin-stall`: a start act that throws stops none after it, and every failure is handed over once, by name", () => {
  const { createApplication } = APP;
  const log = [];
  const handed = [];
  const app = createApplication({
    mounts: [],
    starts: [
      { name: "the sign-in note", act: () => { throw new Error("note broke"); } },
      () => log.push("start:token-check"),
      { name: "the control bar", act: () => { throw new Error("bar broke"); } },
      { name: "the opening screen", act: () => log.push("start:opening-screen") },
    ],
    startFailed: (failures) => handed.push(failures.map((failure) => [failure.name, failure.error.message])),
  });
  app.mount();
  app.start();
  assert.deepStrictEqual(log, ["start:token-check", "start:opening-screen"], "an act after a throwing one never ran");
  assert.deepStrictEqual(handed, [[["the sign-in note", "note broke"], ["the control bar", "bar broke"]]],
    "the failures were not handed over once, in order, by name");
});

test("`#2569 walk-boot-signin-stall`: with no one to hand failures to, every act still runs and the first failure is thrown after them", () => {
  const { createApplication } = APP;
  const log = [];
  const app = createApplication({
    mounts: [],
    starts: [() => { throw new Error("first broke"); }, () => log.push("start:after"), () => { throw new Error("second broke"); }],
  });
  app.mount();
  assert.throws(() => app.start(), /first broke/, "a start failure with nobody to hand it to was swallowed");
  assert.deepStrictEqual(log, ["start:after"], "the act after a throwing one never ran");
});

test("`#2569 walk-boot-signin-stall`: a failure handler that throws itself does not escape start()", () => {
  const { createApplication } = APP;
  const log = [];
  const app = createApplication({
    mounts: [],
    starts: [() => { throw new Error("broke"); }, () => log.push("start:after")],
    startFailed: () => { throw new Error("the handler broke too"); },
  });
  app.mount();
  app.start();
  assert.deepStrictEqual(log, ["start:after"]);
});

test("`#3469` review: post-facto labels forget their applied states with the revisions, and a late channel list folds nothing", async () => {
  const { mountPostFactoLabels } = APP;
  // The picker's elements, as far as mounting and forgetting it touch them.
  const els = new Map();
  const byId = (id) => {
    if (!els.has(id)) {
      els.set(id, {
        hidden: false, textContent: "", value: "", children: [],
        addEventListener() {}, removeEventListener() {},
        replaceChildren(...kids) { this.children = kids; },
        setAttribute() {}, getAttribute: () => null,
      });
    }
    return els.get(id);
  };
  const patched = [];
  let landList;
  const labels = mountPostFactoLabels({
    byId,
    entries: () => [],
    refreshLabels: async () => {},
    canon: () => ({ channel: "C1", messages: [] }),
    selectedChannel: () => "C1",
    threading: () => false,
    patchFlatRows: (change) => {
      patched.push(change({ id: "m1", content: "words", labels: [], plain_labels: [], manual_labels: [] }));
    },
    holdingRow: (id, act) => act(),
    isPinned: () => false,
    togglePin: async () => {},
    writeLabel: async () => { throw new Error("no write in this test"); },
    readChannelLabels: () => new Promise((resolve) => { landList = resolve; }),
    followPlacement: () => {},
    saveChannelScope: () => {},
    online: () => true,
    narrow: () => false,
    visibleViewport: () => ({ top: 0, height: 800, width: 1200 }),
    guard: (run) => { void run(); },
  });
  const settle = async () => { for (let at = 0; at < 5; at += 1) await new Promise((r) => setImmediate(r)); };
  const state = { channel_id: "C1", message_id: "m1", revision: 5,
    labels: ["kvm"], plain_labels: [], manual_labels: ["#kvm"], derived: true };
  labels.onLabelsEvent(state);
  labels.onLabelsEvent(state);
  assert.equal(patched.length, 1, "one revision applied twice");
  // A catch-up list on the wire when the credential goes folds nothing behind
  // the clear, however complete it is.
  labels.noteRead({ labels_revision: 6, channel: { id: "C1" } });
  labels.forget();
  landList({ messages: [state], revision: 6 });
  await settle();
  assert.equal(patched.length, 1, "a superseded channel list put the labels back");
  // The applied states went with the revisions, unlike the toggle's forget:
  // the same revision is news again to the next credential.
  labels.onLabelsEvent(state);
  assert.equal(patched.length, 2, "an applied state survived the credential");
  assert.deepStrictEqual(patched[1].manual_labels, ["#kvm"]);
});

test("`#3469` beside `#3510`: the render stamp's forget takes the flat map and the tried stamps, and an old flight's finally keeps the new one", async () => {
  const { mountRenderStamp } = APP;
  const row = { id: "m1", content: "see message 942", content_html: "<p>see message 942</p>\n" };
  const calls = [];
  const releases = [];
  const patched = [];
  let saves = 0;
  const stamp = mountRenderStamp({
    canon: () => ({ channel: "C1", messages: [], threads: [] }),
    selectedChannel: () => "C1",
    threading: () => false,
    listedMessages: () => [row],
    patchFlatRows: (change) => patched.push(change(row)),
    readRenderedBodies: (channel, ids) => {
      calls.push([channel, ids]);
      return new Promise((resolve) => releases.push(resolve));
    },
    redrawHeld: () => {},
    reloadPins: () => {},
    saveChannelScope: () => { saves += 1; },
  });
  const settle = async () => { for (let at = 0; at < 5; at += 1) await new Promise((r) => setImmediate(r)); };
  const read = (render_stamp, messages = []) => stamp.noteRead({ render_stamp, channel: { id: "C1" }, messages });
  const answer = (render_stamp) => ({ channel_id: "C1", render_stamp,
    bodies: [{ message_id: "m1", content: row.content, content_html: "<p>see ✉️942</p>\n", heading: null }] });

  read("stamp-a", [row]);
  assert.equal(stamp.flatRender("C1").stamp, "stamp-a");
  read("stamp-b");
  read("stamp-c");
  assert.equal(calls.length, 1, "fixture: the second read isn't the pending one");
  assert.deepStrictEqual([...stamp.flatRender("C1").stale], ["m1"]);

  stamp.forget();
  assert.equal(stamp.flatRender("C1").stamp, null, "a flat channel kept its stamp");
  assert.deepStrictEqual([...stamp.flatRender("C1").stale], [], "a flat channel kept its stale rows");
  // The very stamp the old flight tried is the replacement's to try, and its
  // flight stands where the old one did.
  read("stamp-b");
  assert.equal(calls.length, 2, "the tried stamp survived the forget");

  // The old answer lands behind the new flight. Its continuation folds
  // nothing and its `finally` clears nothing: a further read still finds a
  // flight out, so it waits in pending instead of asking at once.
  releases[0](answer("stamp-b"));
  await settle();
  assert.deepStrictEqual(patched, [], "a superseded flight patched the replacement's rows");
  assert.equal(saves, 0, "a superseded flight saved the scope");
  read("stamp-c");
  assert.equal(calls.length, 2,
    "the old flight's finally took the replacement's flight down with it");

  // The replacement's flight finishes its own work, then notes the read that
  // landed while it was out — pending still works for the generation that
  // owns it.
  releases[1](answer("stamp-b"));
  await settle();
  assert.equal(patched.length, 1);
  assert.equal(calls.length, 3, "the replacement's pending read wasn't noted");
  releases[2](answer("stamp-c"));
  await settle();
  assert.equal(stamp.flatRender("C1").stamp, "stamp-c");
  assert.deepStrictEqual([...stamp.flatRender("C1").stale], []);
});
