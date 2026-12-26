// The browser's generated validators accept what the server sends and refuse what it cannot.
//
// `contract/samples.json` is serialized by the real Rust types (`tests/contract.rs` fails when it is
// stale), so every sample passing here is the claim "the page accepts every answer this server can
// give": every union variant, and every optional field both present and omitted. The refusals
// below are the other half. A validator that accepted everything would pass the first half alone.
//
// `web/contract.js` is loaded exactly as the page loads it: as a classic script into a fresh global,
// with no module loader and no Ajv package present. That is what proves the generated file is
// standalone, which is what lets it be served with no build step.
//
// Run with `node tests/js/contract.test.mjs`; `cargo test --test integration contract::` runs it too.

import { test } from "node:test";
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath, pathToFileURL } from "node:url";
import vm from "node:vm";

const ROOT = join(dirname(fileURLToPath(import.meta.url)), "..", "..");
const read = (path) => readFileSync(join(ROOT, path), "utf8");

const SCHEMA = JSON.parse(read("contract/vibe-talk.schema.json"));
const SAMPLES = JSON.parse(read("contract/samples.json"));
const DECLARATIONS = read("web/contract.d.ts");
const MODULE_DECLARATIONS = read("web/src/contract/validators.d.ts");

function loadContract() {
  const context = vm.createContext({});
  vm.runInContext(read("web/contract.js"), context, { filename: "contract.js" });
  return context.VibeTalkContract;
}

/** web/src/contract, through its typed facade, built as the page build builds it. */
async function loadModule() {
  const { moduleForTests } = await import(pathToFileURL(join(ROOT, "web", "build.mjs")).href);
  return moduleForTests("src/contract/index.ts");
}
const definition = (name) => SCHEMA.$defs[name];
const clone = (value) => JSON.parse(JSON.stringify(value));

// The same behaviour, of both: the classic global the legacy script and a cached page load, and the
// ES module the page's modules import (`#624 voice-page-modularity`), each held to every case.
for (const [label, contract] of [["web/contract.js", loadContract()], ["web/src/contract", await loadModule()]]) {
  test(`${label}: the browser knows exactly the roots the schema names`, () => {
    const roots = SCHEMA.anyOf.map((root) => root.$ref.replace("#/$defs/", ""));
    assert.deepEqual([...contract.roots], roots);
    assert.deepEqual(Object.keys(SAMPLES).sort(), [...roots].sort());
    // Nothing a page script holds can replace a validator: the global is frozen, and a module's
    // exports cannot be assigned by whoever imports them.
    if (label === "web/contract.js") assert.ok(Object.isFrozen(contract), "a page script could replace a validator");
    else assert.throws(() => { contract.decode = null; }, TypeError, "an importer could replace a validator");
    assert.ok(Object.isFrozen(contract.roots), "the list of roots can be changed");
  });

  test(`${label}: every sample the Rust types serialize is accepted`, () => {
    for (const [root, samples] of Object.entries(SAMPLES)) {
      assert.ok(samples.length > 0, `${root} has no samples`);
      for (const sample of samples) {
        assert.equal(contract.is(root, sample), true, `${root} refused ${JSON.stringify(sample)}`);
        assert.deepEqual(contract.decode(root, clone(sample)), sample);
      }
    }
  });

  test(`${label}: removing any required field of a sample is refused, naming the field`, () => {
    let refusals = 0;
    for (const [root, samples] of Object.entries(SAMPLES)) {
      const required = definition(root).required || [];
      for (const sample of samples) {
        for (const field of required) {
          const broken = clone(sample);
          delete broken[field];
          assert.equal(contract.is(root, broken), false, `${root} accepted a value without ${field}`);
          assert.throws(() => contract.decode(root, broken), (error) => {
            assert.equal(error.contract, root);
            assert.match(error.message, new RegExp(`^malformed ${root}: .*'${field}'`));
            return true;
          });
          refusals += 1;
        }
      }
    }
    assert.ok(refusals > 100, `only ${refusals} refusals were exercised`);
  });

  test(`${label}: a wrong type, a wrong enum spelling, and a non-object are refused`, () => {
    const config = clone(SAMPLES.ClientConfigResponse[0]);
    assert.equal(contract.is("ClientConfigResponse", { ...config, live_poll_seconds: "5" }), false);
    assert.equal(contract.is("ClientConfigResponse", { ...config, token_scope: "admin" }), false);
    assert.equal(contract.is("ClientConfigResponse", { ...config, channels: [{ id: "1" }] }), false);
    const message = clone(SAMPLES.Message[0]);
    assert.equal(contract.is("Message", { ...message, author_is_bot: "no" }), false);
    // `#219 emoji-reactions`: a tally without its emoji, with a count that is not a count, or a list
    // that is not a list.
    const reacted = clone(SAMPLES.Message[1]);
    assert.ok(Array.isArray(reacted.reactions) && reacted.reactions.length > 0, "no sample carries reactions");
    for (const reactions of [[{ count: 1 }], [{ emoji: "👀", count: "1" }], [{ emoji: "👀", count: -1 }], "👀"]) {
      assert.equal(contract.is("Message", { ...reacted, reactions }), false,
        `Message accepted reactions ${JSON.stringify(reactions)}`);
    }
    for (const value of [null, undefined, "text", 3, []]) {
      assert.equal(contract.is("Message", value), false, `Message accepted ${JSON.stringify(value)}`);
    }
    assert.throws(() => contract.decode("Message", null), /^Error: malformed Message: /);
  });

  test(`${label}: a channel layout's flag word is 16 bits with the reserved bits zero`, () => {
    // `#2426` R5a: bits 0-8 are in use (long, attachments, root, done, partial, bot, noise, blank,
    // reacted). Bit 9 is a system row (`#3453`), reserved in the contract slice before anything
    // sets it, so this page accepts it when a later server starts; 10-15 stay reserved and
    // always 0, so no word exceeds 1023.
    const layout = clone(SAMPLES.ChannelLayoutResponse[0]);
    const withFlags = (flags) => ({ ...layout, entries: { ...layout.entries, flags } });
    assert.equal(contract.is("ChannelLayoutResponse", withFlags([0, 511, 256, 512, 1023])), true);
    for (const flags of [[1024], [0, 1 << 15], [-1], [1.5], ["1"]]) {
      assert.equal(contract.is("ChannelLayoutResponse", withFlags(flags)), false,
        `a flag word ${JSON.stringify(flags)} was accepted`);
    }
    // A refused layout says nothing (a null total), never "no messages".
    const refused = clone(SAMPLES.ChannelLayoutResponse[1]);
    assert.equal(refused.total, null);
    assert.equal(contract.is("ChannelLayoutResponse", refused), true);
  });

  test(`${label}: an extra field is tolerated, so the server may add one without breaking an open page`, () => {
    for (const [root, samples] of Object.entries(SAMPLES)) {
      for (const sample of samples) {
        if (sample && typeof sample === "object" && !Array.isArray(sample)) {
          const extended = { ...clone(sample), a_field_from_a_newer_server: true };
          assert.equal(contract.is(root, extended), true, `${root} refused an unknown extra field`);
        }
      }
    }
  });

  test(`${label}: an unknown root is a programming error, not a refusal`, () => {
    assert.throws(() => contract.is("NoSuchType", {}), /NoSuchType/);
    assert.throws(() => contract.decode("NoSuchType", {}), /NoSuchType/);
  });

  test(`${label}: vibe-talk-v1 frames: an unknown tag is skipped, a malformed known one is refused`, () => {
    const decodeFrame = (value) => contract.decodeTagged("VibeTalkV1ServerFrame", value);
    for (const frame of SAMPLES.VibeTalkV1ServerFrame) {
      assert.deepEqual(decodeFrame(clone(frame)), frame);
    }
    // A peer may add frame types; the README says a client ignores the ones it does not know.
    assert.equal(decodeFrame({ type: "ping" }), null);
    assert.equal(decodeFrame({ type: 7 }), null);
    assert.equal(decodeFrame({}), null);
    assert.equal(decodeFrame(null), null);
    assert.equal(decodeFrame("transcript"), null);
    assert.equal(decodeFrame([]), null);
    // A frame whose type IS known has to be well formed. The README says a transcript's role is
    // `user` or `assistant`; a page that guessed at anything else would mislabel who said it.
    assert.throws(
      () => decodeFrame({ type: "transcript", role: "agent", text: "hi" }),
      /^Error: malformed VibeTalkV1ServerFrame: /
    );
    assert.throws(() => decodeFrame({ type: "transcript", role: "user" }), /'text'/);
    assert.throws(
      () => decodeFrame({ type: "transcript", role: "agent", text: "hi" }),
      /\/role must be one of "user", "assistant"$/
    );
    assert.throws(() => decodeFrame({ type: "error", message: 3 }), /\/message must be/);
    // Strict decoding of the whole union still refuses a tag it does not know.
    assert.equal(contract.is("VibeTalkV1ServerFrame", { type: "ping" }), false);
    assert.throws(() => contract.decode("VibeTalkV1ServerFrame", { type: "ping" }), /\/type must be one of/);
    // The per-variant validators behind this are not part of the contract's surface.
    assert.throws(() => contract.is("VibeTalkV1ServerFrame/transcript", {}), /no contract type/);
    // Optional fields really are optional, and an extra one is ignored like the Rust peer ignores it.
    assert.deepEqual(decodeFrame({ type: "turn_complete", later: 1 }), { type: "turn_complete", later: 1 });
    // Only tagged unions can be decoded this way.
    assert.throws(() => contract.decodeTagged("Message", {}), /Message/);
  });
}

test("every root has a declaration the type checker can name", () => {
  for (const root of loadContract().roots) {
    assert.match(
      DECLARATIONS,
      new RegExp(`\\b(interface|type) ${root}\\b`),
      `web/contract.d.ts does not declare ${root}`
    );
    // ...and the module's, which its importers are typed by (`#624 voice-page-modularity`).
    assert.match(MODULE_DECLARATIONS, new RegExp(`^export (interface|type) ${root}\\b`, "m"),
      `web/src/contract/validators.d.ts does not declare ${root}`);
  }
  assert.match(DECLARATIONS, /declare const VibeTalkContract:/);
  for (const name of ["roots", "is", "decode", "decodeTagged"]) {
    assert.match(MODULE_DECLARATIONS, new RegExp(`^export declare (const|function) ${name}\\b`, "m"), name);
  }
});

// `el()` in web/voice.js is typed by web/src/view/dom/ids.ts, which web/ids.mjs generates from the
// markup (`#624 voice-page-modularity`), so the checker knows `.value` and `.checked` exist on the page's
// form controls. Generated code can be wrong, so this reads the markup on its own, by a different way
// from the generator's, and holds the generated module's form controls to it: an id missing types as a
// plain HTMLElement, and an id that no longer exists is a claim about a page this repository does not
// serve.
test("the generated element ids type exactly voice.html's form controls", () => {
  const html = read("web/voice.html").replace(/<!--[\s\S]*?-->/g, " ");
  const generated = read("web/src/view/dom/ids.ts");
  const TYPE_OF_TAG = {
    input: "HTMLInputElement",
    textarea: "HTMLTextAreaElement",
    select: "HTMLSelectElement",
    button: "HTMLButtonElement",
  };
  const fromHtml = {};
  for (const [, tag, attributes] of html.matchAll(/<(input|textarea|select|button)\b([^>]*)>/g)) {
    const id = /\sid="([^"]+)"/.exec(attributes);
    if (id) {
      (fromHtml[TYPE_OF_TAG[tag]] ||= []).push(id[1]);
    }
  }
  const fromGenerated = {};
  for (const [, id, type] of generated.matchAll(/^ {2}"([^"]+)": (\w+);$/gm)) {
    if (Object.values(TYPE_OF_TAG).includes(type)) (fromGenerated[type] ||= []).push(id);
  }
  const sorted = (lists) =>
    Object.fromEntries(Object.entries(lists).map(([type, ids]) => [type, [...ids].sort()]));
  assert.deepEqual(sorted(fromGenerated), sorted(fromHtml));
});
