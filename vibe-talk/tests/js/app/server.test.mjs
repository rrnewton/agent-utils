// Tests for web/src/app/server.ts on its own (`#624 voice-page-modularity`): the ports,
// storages and server are each made on first use, the on-use storages make nothing early,
// and a request carries the token. The page over the same factory is in ../page/.

import { test } from "node:test";
import assert from "node:assert/strict";

import { moduleForTests } from "../../../web/build.mjs";

const APP = await moduleForTests("src/app/index.ts");

function fakeStorage() {
  const held = new Map();
  return {
    getItem: (key) => held.get(key) ?? null,
    setItem: (key, value) => held.set(key, String(value)),
    removeItem: (key) => held.delete(key),
  };
}

function makeAccess() {
  const device = fakeStorage();
  const windowStore = fakeStorage();
  const asked = [];
  globalThis.localStorage = device;
  globalThis.sessionStorage = windowStore;
  device.setItem("vibe-talk.token", "tok-123");
  const access = APP.createServerAccess({
    credentialInvalid: () => asked.push("refused"),
    noteAsked: () => asked.push("noteAsked"),
    chatServiceOf: (channel) => channel === "C1" ? "Slack" : channel === "111" ? "Discord" : "the chat service",
  });
  return { access, device, windowStore, asked };
}

test("the ports, settings and server are made once, on first use", () => {
  const { access, device, windowStore } = makeAccess();
  const onUse = access.deviceStorageOnUse();
  onUse.setItem("k", "v");
  assert.equal(device.getItem("k"), "v", "the on-use storage made no port until used, then the device's");
  assert.equal(access.browserPorts(), access.browserPorts(), "the ports are one instance");
  assert.equal(access.deviceSettings(), access.deviceSettings(), "the settings are one instance");
  assert.equal(access.theServer(), access.theServer(), "the server is one instance");
  access.windowStorage().setItem("w", "1");
  assert.equal(windowStore.getItem("w"), "1");
  assert.equal(device.getItem("w"), null, "the window's storage is not the device's");
});

test("a request carries the token and hands back the answer", async () => {
  const { access } = makeAccess();
  const seen = [];
  globalThis.fetch = async (path, init) => {
    seen.push([path, init.headers.Authorization]);
    return {
      ok: true, status: 200,
      headers: { get: () => null },
      text: async () => JSON.stringify({ answer: 42 }),
    };
  };
  const answer = await access.api("/api/v1/thing");
  assert.deepEqual(answer, { answer: 42 });
  assert.deepEqual(seen, [["/api/v1/thing", "Bearer tok-123"]]);
  let ran = false;
  access.clockOnUse().setTimeout(() => { ran = true; }, 0);
  await new Promise((resolve) => setTimeout(resolve, 10));
  assert.equal(ran, true, "the clock on use runs on the browser's timers");
});

test("`#3471 provider-name-from-backend`: a timeout names its path's channel's service, and vibe-talk otherwise", () => {
  const { access } = makeAccess();
  assert.equal(access.actorFor("/api/v1/channels/C1/timeline?view=main"), "Slack");
  assert.equal(access.actorFor("/api/v1/channels/111/page"), "Discord");
  assert.equal(access.actorFor("/api/v1/channels/999/timeline"), "The chat service");
  // Nothing here asked a chat service, so nothing here may blame one.
  assert.equal(access.actorFor("/api/v1/client-config"), "vibe-talk");
  assert.equal(access.actorFor("/api/v1/search?q=x"), "vibe-talk");
});

test("the token is the device's, and a token under the old name is a sign-out by the rename", () => {
  const { access, device } = makeAccess();
  device.removeItem("vibe-talk.token");
  assert.equal(access.token(), "");
  assert.equal(access.signedOutByRename(), false);
  device.setItem("gent-talk.token", "old-token-aaaaaaaaaaaa");
  assert.equal(access.signedOutByRename(), true, "a token under the old name is a sign-out by the rename");
  assert.equal(access.token(), "", "the old token is not silently taken up");
  access.credentialStore().keep("write-token-aaaaaaaaaaaaaaaa");
  assert.equal(access.token(), "write-token-aaaaaaaaaaaaaaaa");
  assert.equal(access.signedOutByRename(), false, "a token under the current name ends the rename's sign-out");
  assert.equal(access.credentialStore(), access.credentialStore(), "the credential store is one instance");
});
