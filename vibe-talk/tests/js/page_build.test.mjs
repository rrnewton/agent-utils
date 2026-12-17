// The page build (web/build.mjs): what it writes, and that what it writes is the page.
//
// `#624 voice-page-modularity`. The server embeds this build's output, so a fault here is a fault in
// every page served. These check the properties the server and the browser rely on: each hashed name
// is its bytes' hash; the shell differs from the source shell in its asset tags and nowhere else;
// the minified script keeps every top-level name and its strictness; a source map resolves a
// position in the minified file to the right line of the right source; nothing names the machine it
// was built on; two builds of the same sources are the same bytes.

import { test as nodeTest } from "node:test";

// A throw at this module's top level (a source read for a probe, say) stops every later
// test() from registering, and the run then reports only the tests it happened to reach
// (`#624 voice-page-modularity` final entry lost 16 of 25 that way). Count registrations
// and fail the process loudly below the floor, so a short suite can never read as a pass.
let registered = 0;
const test = (...args) => { registered += 1; return nodeTest(...args); };
process.on("exit", () => {
  if (registered < 25) {
    console.error(`page_build: only ${registered} tests registered, below the floor of 25`);
    process.exitCode = 1;
  }
});
import assert from "node:assert/strict";
import { spawnSync } from "node:child_process";
import { cpSync, existsSync, mkdtempSync, readFileSync, readdirSync, rmSync, statSync, writeFileSync } from "node:fs";
import { SourceMap } from "node:module";
import { tmpdir } from "node:os";
import { dirname, join } from "node:path";
import { pathToFileURL } from "node:url";
import vm from "node:vm";

import {
  ENTRY_IMPORTS, ENTRY_MODULE, blankEntryImports, build, decodeMappings, digest, encodeMappings, entryImportsModule, entryPrelude, entryScriptPart,
  joinMaps, linkShell, loadTool, moduleForTests, parseScript, requireOutside, requireStrict,
} from "../../web/build.mjs";
import { ASSEMBLED, SHELL, WEB, moduleSources, partsOf, readWeb, shellScripts, shellStyles } from "../../web/page_sources.mjs";
import { PACKAGES, checkArchitecture } from "../../web/architecture.mjs";
import { buildGraph, packageOf, specifiersOf, summarize } from "../../web/import_graph.mjs";

const scratch = mkdtempSync(join(tmpdir(), "vibe-talk-page-build-"));
process.on("exit", () => rmSync(scratch, { recursive: true, force: true }));

const OUT = join(scratch, "web");
const MANIFEST = await build(OUT);
const read = (path) => readFileSync(join(OUT, path));
const text = (path) => read(path).toString("utf8");
const relativePath = (path) => path.replace(/^\//, "");
const SCRIPT_PATH = relativePath(MANIFEST.assets.script.path);
const STYLE_PATH = relativePath(MANIFEST.assets.style.path);

/** Every file below `root`, as a path relative to it, sorted. */
const tree = (root, prefix = "") =>
  readdirSync(join(root, prefix)).sort().flatMap((name) => {
    const path = prefix ? `${prefix}/${name}` : name;
    return statSync(join(root, path)).isDirectory() ? tree(root, path) : [path];
  });

test("each hashed file is named by the hash of its bytes, and the page build is the script's", () => {
  for (const asset of [MANIFEST.assets.script, MANIFEST.assets.style]) {
    for (const path of [asset.path, asset.map]) {
      const found = /^\/assets\/voice\.([0-9a-f]{32})\.(?:js|css)(?:\.map)?$/.exec(path);
      assert.ok(found, `${path} is not an assets/voice.<hash> name`);
      assert.equal(digest(read(relativePath(path))), found[1], `${path} does not hold the bytes its name says`);
    }
  }
  assert.equal(MANIFEST.page_build, digest(read(SCRIPT_PATH)));
  assert.deepStrictEqual(tree(OUT).filter((path) => path.startsWith("assets/")).sort(),
    [SCRIPT_PATH, relativePath(MANIFEST.assets.script.map), STYLE_PATH, relativePath(MANIFEST.assets.style.map)].sort(),
    "assets/ holds something besides the two files and their maps");
});

test("assets.json's digests are the files as written", () => {
  for (const [path, want] of Object.entries(MANIFEST.files)) assert.equal(digest(read(path)), want, path);
  assert.deepStrictEqual(JSON.parse(text("assets.json")), MANIFEST);
  assert.equal(MANIFEST.tools.esbuild, "0.28.2", "the build ran another esbuild than the lockfile pins");
});

test("`#1919 vibe-talk-esbuild-gomaxprocs`: the esbuild service inherits a capped GOMAXPROCS unless one is already set", () => {
  // A fresh node process, so the parent suite's own service cannot stand in for this one's:
  // load esbuild, run one transform (which starts its Go service), then read that service's
  // own environment back out of /proc where the host has one.
  const probe = `
    import { loadTool } from ${JSON.stringify(pathToFileURL(join(WEB, "build.mjs")).href)};
    import { existsSync, readdirSync, readFileSync } from "node:fs";
    const esbuild = loadTool("esbuild");
    await esbuild.transform("let probe = 1;", { loader: "js" });
    let service = null;
    if (existsSync("/proc")) {
      for (const name of readdirSync("/proc")) {
        if (!/^[0-9]+$/.test(name)) continue;
        try {
          const cmd = readFileSync("/proc/" + name + "/cmdline", "utf8");
          if (!cmd.includes("esbuild") || !cmd.includes("--service")) continue;
          const stat = readFileSync("/proc/" + name + "/stat", "utf8");
          if (Number(stat.slice(stat.lastIndexOf(")") + 2).split(" ")[1]) !== process.pid) continue;
          const entry = readFileSync("/proc/" + name + "/environ", "utf8").split("\\0")
            .find((part) => part.startsWith("GOMAXPROCS="));
          service = entry ? entry.slice("GOMAXPROCS=".length) : null;
        } catch { /* the service exited between listing and reading */ }
      }
    }
    console.log(JSON.stringify({ node: process.env.GOMAXPROCS ?? null, service }));
  `;
  const run = (gomaxprocs) => {
    const env = { ...process.env };
    if (gomaxprocs === null) delete env.GOMAXPROCS;
    else env.GOMAXPROCS = gomaxprocs;
    const runResult = spawnSync(process.execPath, ["--input-type=module", "-e", probe],
      { cwd: join(WEB, ".."), env, encoding: "utf8", timeout: 60000 });
    assert.equal(runResult.status, 0, `the esbuild probe failed: ${runResult.stderr}`);
    return JSON.parse(runResult.stdout.trim().split("\n").at(-1));
  };
  assert.deepStrictEqual(run(null), { node: "4", service: existsSync("/proc") ? "4" : null },
    "with no GOMAXPROCS set, esbuild's service must start capped at 4");
  assert.equal(run("7").node, "7", "a GOMAXPROCS the caller already set must be left alone");
});

test("the shell is the source shell with its script tags made one and its stylesheet links made one, and nothing else changed", () => {
  const source = readWeb(SHELL);
  const scripts = shellScripts(source);
  const styles = shellStyles(source);
  assert.deepStrictEqual(MANIFEST.assets.script.sources, scripts);
  assert.deepStrictEqual(MANIFEST.assets.style.sources, styles);
  let expected = source;
  scripts.forEach((name, i) => {
    expected = expected.replace(new RegExp(`( *)<script src="/${name}"></script>\\n`),
      (_, indent) => (i === 0 ? `${indent}<script src="/${SCRIPT_PATH}"></script>\n` : ""));
  });
  styles.forEach((name, i) => {
    expected = expected.replace(new RegExp(`( *)<link rel="stylesheet" href="/${name}" />\\n`),
      (_, indent) => (i === 0 ? `${indent}<link rel="stylesheet" href="/${STYLE_PATH}" />\n` : ""));
  });
  assert.notEqual(expected, source);
  assert.equal(text(SHELL), expected);
  assert.deepStrictEqual(shellScripts(text(SHELL)), [SCRIPT_PATH]);
  assert.deepStrictEqual(shellStyles(text(SHELL)), [STYLE_PATH]);
});

test("`#624 voice-page-modularity`: the element ids module is what web/ids.mjs generates from the shell's markup", async () => {
  const { IDS_MODULE, idsModule } = await import(pathToFileURL(join(WEB, "ids.mjs")).href);
  assert.equal(readFileSync(join(WEB, IDS_MODULE), "utf8"), idsModule(readFileSync(join(WEB, SHELL), "utf8")),
    `${IDS_MODULE} is stale: run \`node web/ids.mjs --write\``);
});

test("`#624 voice-page-modularity`: the id generator refuses one id given twice, and reads no comment as markup", async () => {
  const { elementIds } = await import(pathToFileURL(join(WEB, "ids.mjs")).href);
  assert.throws(() => elementIds('<div id="a"></div><span id="a"></span>'), /two elements the id "a"/);
  assert.deepStrictEqual([...elementIds('<!-- <input id="gone"> --><input id="kept"><svg id="art"></svg>')],
    [["kept", "HTMLInputElement"], ["art", "HTMLElement"]]);
});

test("`#624 voice-page-modularity`: an assembled sheet's parts are each a run of complete top-level rules, listed once, in order", () => {
  for (const name of Object.keys(ASSEMBLED)) {
    const parts = partsOf(name);
    assert.equal(new Set(parts).size, parts.length, `${name} lists a part twice`);
    for (const part of parts) {
      // Comments and strings out, then the braces: never closed before opened, and all closed by the
      // part's end, so no part begins or ends inside a rule, a media block or a keyframes block.
      const text = readFileSync(join(WEB, part), "utf8").replace(/\/\*[\s\S]*?\*\//g, "").replace(/"(?:[^"\\]|\\.)*"|'(?:[^'\\]|\\.)*'/g, "");
      let depth = 0;
      for (const char of text) {
        if (char === "{") depth += 1;
        else if (char === "}") depth -= 1;
        assert.ok(depth >= 0, `${part} closes a block it never opened`);
      }
      assert.equal(depth, 0, `${part} ends inside a block`);
    }
    // Every part listed is used, and nothing else under the sheet's directory is left out of it.
    const directory = dirname(parts[0]);
    const present = readdirSync(join(WEB, directory)).filter((file) => file.endsWith(".css")).map((file) => `${directory}/${file}`);
    assert.deepStrictEqual([...present].sort(), [...parts].sort(), `${directory} holds parts ${name} does not list, or lists parts it lacks`);
  }
});

test("the plain addresses an older shell names: /voice.js the whole new script, the rest as written", () => {
  assert.deepStrictEqual(read("voice.js"), read(SCRIPT_PATH));
  for (const name of ["contract.js", "style.css", "voice.css", "manifest.webmanifest"]) {
    // An assembled sheet (`ASSEMBLED`, plan step 18) is served as its parts joined in order.
    const source = ASSEMBLED[name] ? Buffer.from(readWeb(name), "utf8") : readFileSync(join(WEB, name));
    assert.deepStrictEqual(read(name), source, name);
  }
  for (const name of readdirSync(join(WEB, "icons"))) {
    assert.deepStrictEqual(read(`icons/${name}`), readFileSync(join(WEB, "icons", name)), name);
  }
});

/** The names a script declares at its top level, by the pinned TypeScript parser. */
function topLevelNames(name, text) {
  const { ts, file } = parseScript(name, text);
  const names = [];
  const bound = (node) => {
    if (ts.isIdentifier(node)) names.push(node.text);
    else for (const element of node.elements) if (!ts.isOmittedExpression(element)) bound(element.name);
  };
  for (const statement of file.statements) {
    if (ts.isVariableStatement(statement)) statement.declarationList.declarations.forEach((d) => bound(d.name));
    else if ((ts.isFunctionDeclaration(statement) || ts.isClassDeclaration(statement)) && statement.name) {
      names.push(statement.name.text);
    }
  }
  return names;
}

/** The local names a module's import declarations bind, by the pinned TypeScript parser. */
function importedNames(name, text) {
  const { ts, file } = parseScript(name, text);
  const names = [];
  for (const statement of file.statements) {
    if (!ts.isImportDeclaration(statement) || !statement.importClause) continue;
    if (statement.importClause.name) names.push(statement.importClause.name.text);
    const bindings = statement.importClause.namedBindings;
    if (!bindings) continue;
    if (ts.isNamespaceImport(bindings)) names.push(bindings.name.text);
    else for (const element of bindings.elements) names.push(element.name.text);
  }
  return names;
}

test("the script is strict throughout, declares every entry source's top-level name at its own top level, and links its map", () => {
  const script = text(SCRIPT_PATH);
  assert.ok(script.startsWith('"use strict";\n'), "the joined script does not open in strict mode");
  const declared = new Set(topLevelNames("bundle.js", script));
  const entryNames = topLevelNames(ENTRY_MODULE, readWeb(ENTRY_MODULE));
  let checked = 0;
  for (const top of entryNames) {
    assert.ok(declared.has(top), `${ENTRY_MODULE}'s top-level ${top} is not declared at the bundle's top level`);
    checked += 1;
  }
  assert.equal(checked, entryNames.length, "not every entry top-level name was checked");
  assert.ok(checked > 1000 && entryNames.includes("takePairingCode"), `only ${checked} entry top-level names were checked`);
  const mapPath = MANIFEST.assets.script.map;
  assert.ok(script.endsWith(`\n//# sourceMappingURL=${mapPath}\n`), "the script does not name its map last");
  assert.ok(text(STYLE_PATH).endsWith(`/*# sourceMappingURL=${MANIFEST.assets.style.map} */\n`));
});

test("`#1847 vibe-talk-slack-communication-audit`: the built page holds no Slack API endpoint", () => {
  // The page must never contact Slack directly: every chat request goes to this
  // server, which alone holds the token. A Slack API host in the bundle would
  // be a direct-contact path. Workspace permalink hosts (`*.slack.com/archives/`)
  // are navigation links the server hands the page for "Open in Slack" and are
  // never fetched; the API endpoints below are the contact surface.
  const forbidden = ["slack.com/api", "api.slack.com", "hooks.slack.com"];
  for (const path of [SCRIPT_PATH, STYLE_PATH, "voice.html", "voice.js", "contract.js"]) {
    const body = text(path);
    for (const host of forbidden) {
      assert.ok(!body.includes(host), `${path} holds the Slack API endpoint ${host}`);
    }
  }
});

test("an error the page throws is reported at the line of its source it was thrown from", async () => {
  // Run with no browser at all, the unminified prelude and entry part and the page build's
  // script stop on the same missing global, at the same statement: each stack, mapped back
  // through its own map, must name the same source and line.
  const thrown = (code, filename, context) => {
    try {
      new vm.Script(code, { filename }).runInContext(context);
    } catch (error) {
      const at = new RegExp(`${filename.replace(/\./g, "\\.")}:(\\d+):(\\d+)`).exec(error.stack);
      assert.ok(at, `no frame in ${filename}: ${error.stack}`);
      return { message: error.message, line: Number(at[1]) - 1, column: Number(at[2]) - 1 };
    }
    return assert.fail(`${filename} ran to the end without a browser`);
  };
  const mapped = (at, payload) => {
    const found = new SourceMap(payload).findEntry(at.line, at.column);
    return { message: at.message, source: found.originalSource, line: found.originalLine };
  };
  const plainPrelude = await entryPrelude(loadTool("esbuild"), WEB, { minify: false });
  const plainEntry = await entryScriptPart(loadTool("esbuild"), WEB, { minify: false });
  const context = vm.createContext({});
  new vm.Script(plainPrelude.code, { filename: "prelude.js" }).runInContext(context);
  const fromPlain = mapped(thrown(plainEntry.code, "entry.js", context), plainEntry.map);
  const fromBundle = mapped(thrown(text(SCRIPT_PATH), "bundle.js", vm.createContext({})),
    JSON.parse(text(relativePath(MANIFEST.assets.script.map))));
  assert.ok(fromPlain.source.startsWith("vibe-talk/web/"), `the unminified entry's error maps to ${fromPlain.source}`);
  assert.deepStrictEqual(fromBundle, fromPlain,
    `the bundle's ${fromBundle.message} maps to ${fromBundle.source}:${fromBundle.line + 1}, not ${fromPlain.source}:${fromPlain.line + 1}`);
});


/**
 * The name of the entry module's first top-level constant: a marker for the tests that find a
 * line of the entry in the bundle, taken afresh because `#624 voice-page-modularity` moves what
 * was once there out into modules.
 */
// (Not VibeTalkContract, the entry's first: the contract module in the prelude holds a
// declaration of the same text, and the probe below finds a line by that text.)
const FIRST_CONST = [...readWeb(ENTRY_MODULE).matchAll(/^const (\w+) = /gm)].map((m) => m[1])
  .find((name) => name !== "VibeTalkContract");

test("a position in the minified files maps back to the line of the source it came from", () => {
  const probes = [
    [SCRIPT_PATH, MANIFEST.assets.script.map, ENTRY_MODULE, `const ${FIRST_CONST}=`],
    [SCRIPT_PATH, MANIFEST.assets.script.map, ENTRY_MODULE, "const PAGE_BUILD="],
    [SCRIPT_PATH, MANIFEST.assets.script.map, "src/present/notices/outgoing.ts", "function sendTimingTextWords("],
    [SCRIPT_PATH, MANIFEST.assets.script.map, "src/contract/validators.js", "function decodeTagged("],
    [STYLE_PATH, MANIFEST.assets.style.map, "voice.css", ".send-tick{"],
    [STYLE_PATH, MANIFEST.assets.style.map, "style.css", "body{"],
  ];
  for (const [asset, mapPath, file, needle] of probes) {
    const lines = text(asset).split("\n");
    const line = lines.findIndex((l) => l.includes(needle));
    assert.ok(line >= 0, `${needle} is not in ${asset}`);
    const map = new SourceMap(JSON.parse(text(relativePath(mapPath))));
    const found = map.findEntry(line, lines[line].indexOf(needle));
    const source = readWeb(file);
    const sourceNeedle = needle.replace(/=$/, " =").replace(/\{$/, " {");
    const want = source.slice(0, source.indexOf(sourceNeedle)).split("\n").length - 1;
    assert.ok(source.includes(sourceNeedle), `${sourceNeedle} is not in ${file}`);
    assert.equal(found.originalSource, `vibe-talk/web/${file}`, needle);
    assert.equal(found.originalLine, want, `${needle} maps to line ${found.originalLine + 1}, not ${want + 1}`);
  }
});

test("the shell is refused rather than mis-linked when its tags are not the plain ones the build replaces", () => {
  const shell = (extra) => `<head>\n<link rel="stylesheet" href="/a.css" />\n</head><body>\n${extra}<script src="/a.js"></script>\n</body>`;
  assert.equal(linkShell(shell(""), "/assets/x.js", "/assets/x.css"),
    '<head>\n<link rel="stylesheet" href="/assets/x.css" />\n</head><body>\n<script src="/assets/x.js"></script>\n</body>');
  for (const extra of ['<!--\n<script src="/old.js"></script>\n-->\n', '<script src="/b.js" defer></script>\n',
    '<link rel="stylesheet" href="/print.css" media="print" />\n', '<script src="/b.js"></script><script src="/c.js"></script>\n']) {
    assert.throws(() => linkShell(shell(extra), "/assets/x.js", "/assets/x.css"), /not the plain, one-per-line tags/, extra);
  }
});

test("a copy of the sources changed on purpose builds the same way, and is refused as an output too", async () => {
  // A browser walk's negative control: the page with one thing broken, built exactly as the page is.
  const copy = join(scratch, "patched-sources");
  cpSync(WEB, copy, { recursive: true });
  const entry = join(copy, ENTRY_MODULE);
  writeFileSync(entry, readFileSync(entry, "utf8").replace(`const ${FIRST_CONST} = `, `const ${FIRST_CONST}_PATCHED = `));
  const out = join(scratch, "patched");
  const patched = await build(out, { web: copy });
  assert.notEqual(patched.page_build, MANIFEST.page_build);
  assert.match(readFileSync(join(out, relativePath(patched.assets.script.path)), "utf8"), new RegExp(`const ${FIRST_CONST}_PATCHED=`));
  assert.notEqual(patched.inputs[`vibe-talk/web/${ENTRY_MODULE}`], MANIFEST.inputs[`vibe-talk/web/${ENTRY_MODULE}`]);
  assert.throws(() => requireOutside(join(copy, "out"), copy), /inside/);
});

test("the build refuses to publish over its own sources or the repository", () => {
  for (const out of [WEB, join(WEB, ".."), join(WEB, "..", ".."), join(WEB, "dist"), join(WEB, "..", "contract")]) {
    assert.throws(() => requireOutside(out), /would (replace|become an input)/, out);
  }
  requireOutside(join(WEB, "..", "target", "web"));
  requireOutside(OUT);
});

test("nothing built names the directory it was built in or the one it was built from", () => {
  for (const path of tree(OUT)) {
    const bytes = read(path).toString("latin1");
    for (const local of [WEB, OUT, scratch]) assert.ok(!bytes.includes(local), `${path} names ${local}`);
  }
  for (const map of [MANIFEST.assets.script.map, MANIFEST.assets.style.map]) {
    const { sources, sourcesContent } = JSON.parse(text(relativePath(map)));
    for (const source of sources) {
      assert.match(source, /^vibe-talk\/web\/[\w.-]+(\/[\w.-]+)*$/, `${map} names ${source}`);
      assert.ok(!source.split("/").includes(".."), `${map} names ${source}`);
    }
    assert.deepStrictEqual(sourcesContent, sources.map((source) => {
      const name = source.replace("vibe-talk/web/", "");
      return name === ENTRY_MODULE ? blankEntryImports(readWeb(name)) : readWeb(name);
    }));
  }
});

test("two builds of the same sources are the same bytes, and a rebuild replaces the directory whole", async () => {
  const again = join(scratch, "again");
  await build(again);
  assert.deepStrictEqual(tree(again), tree(OUT));
  for (const path of tree(OUT)) assert.deepStrictEqual(readFileSync(join(again, path)), read(path), path);
  await build(again);
  assert.deepStrictEqual(tree(again), tree(OUT), "a second build into the same directory left or lost a file");
  assert.deepStrictEqual(readdirSync(scratch).filter((name) => name.includes(".tmp-") || name.includes(".old-")), [],
    "a build left its staging directory behind");
});

test("joined maps keep each part's positions, its sources and its names", () => {
  // Two parts, two lines and one line, behind one leading line: the second part's first segment
  // lands on generated line 3 and points into ITS source, at ITS line.
  const first = { version: 3, sources: ["a.js"], sourcesContent: ["A"], names: ["x"],
    mappings: encodeMappings([[[0, 0, 0, 0], [4, 0, 1, 2, 0]], [[1, 0, 5, 0]]]) };
  const second = { version: 3, sources: ["b.js"], sourcesContent: ["B"], names: ["y"],
    mappings: encodeMappings([[[2, 0, 7, 3, 0]]]) };
  const joined = joinMaps([{ lineCount: 2, map: first }, { lineCount: 1, map: second }], 1);
  assert.deepStrictEqual(joined.sources, ["a.js", "b.js"]);
  assert.deepStrictEqual(joined.names, ["x", "y"]);
  assert.deepStrictEqual(decodeMappings(joined.mappings),
    [[], [[0, 0, 0, 0], [4, 0, 1, 2, 0]], [[1, 0, 5, 0]], [[2, 1, 7, 3, 1]]]);
  assert.throws(() => joinMaps([{ lineCount: 1, map: first }], 0), /covers 2 lines of its 1/);
  // Large and negative deltas survive the round trip.
  const wide = [[[0, 0, 40000, 7]], [[3, 0, 2, 1]], [], [[123456, 0, 99999, 0]]];
  assert.deepStrictEqual(decodeMappings(encodeMappings(wide)), wide);
});

test("a script that is not strict throughout is refused rather than made strict by the join", () => {
  const ts = loadTool("typescript");
  requireStrict("ok.js", '// a comment\n/* another */\n"use strict";\nlet a = 1;\n', ts);
  requireStrict("prologue.js", '"a directive";\n\'use strict\';\nlet a = 1;\n', ts);
  requireStrict("wrapped.js", '// generated\n(function () {\n"use strict";\nconst a = 1;\n})();\n', ts);
  for (const [name, code] of [
    ["sloppy.js", "let a = 1;\n"],
    ["late.js", 'let a = 1;\n"use strict";\n'],
    ["escaped.js", '"use\\x20strict";\nlet a = 1;\n'],
    ["tail.js", '(function () {\n"use strict";\n})();\nwindow.x = 1;\n'],
    ["sandwich.js", '(function(){"use strict";})();\nwith (o) { x = 1; }\n(function(){})();\n'],
    ["argument.js", '(function (a) {\n"use strict";\n})(window);\n'],
    ["inner.js", '(function () {\nlet a = 1;\n"use strict";\n})();\n'],
  ]) {
    assert.throws(() => requireStrict(name, code, ts), new RegExp(`${name.replace(".", "\\.")} is not strict throughout`), name);
  }
  assert.throws(() => requireStrict("broken.js", '"use strict";\nlet = ;\n', ts), /broken\.js does not parse/);
});

// ---- The entry module (`#624 voice-page-modularity`, final entry) -------------------------------

test("the entry takes from its modules exactly what its imports name, and no legacy import list remains", () => {
  const names = MANIFEST.entry_imports;
  assert.ok(names.length > 0, "nothing has moved, so this checks nothing");
  assert.deepStrictEqual(MANIFEST.legacy_imports, [], "the build still records a legacy import list");
  assert.ok(!existsSync(join(WEB, "src/legacy/imports.ts")), "web/src/legacy/imports.ts is still there");
  assert.ok(!existsSync(join(WEB, "legacy-imports.d.ts")), "web/legacy-imports.d.ts is still there");
  assert.ok(!existsSync(join(WEB, "voice.js")), "web/voice.js is still there as a source");
  assert.equal(readWeb(ENTRY_IMPORTS), entryImportsModule(readWeb(ENTRY_MODULE)),
    `${ENTRY_IMPORTS} is stale: run node web/build.mjs --write-entry-imports`);
  const imported = importedNames(ENTRY_MODULE, readWeb(ENTRY_MODULE));
  assert.deepStrictEqual([...new Set(imported)].sort(), [...names].sort(),
    "the manifest's entry imports and the entry's import declarations name different things");
  // The contract's validators come to the entry as imports, assembled under the old name there.
  for (const name of ["decode", "decodeTagged", "is", "roots"]) assert.ok(names.includes(name), `the entry no longer takes ${name} from the contract`);
  assert.match(readWeb(ENTRY_MODULE), /const VibeTalkContract = Object\.freeze\(\{ roots, is, decode, decodeTagged \}\);/,
    "the entry no longer assembles the contract under VibeTalkContract");
});

test("every name the entry takes from its modules is one its code still uses", () => {
  // The old imports list's rule, on the entry's imports: a name the entry no longer needs comes
  // off its imports. A name read only in a comment, only in its import declaration, or only as a
  // property (`x.name`, `{ name: ... }`), is not a use.
  const { ts, file } = parseScript(ENTRY_MODULE, readWeb(ENTRY_MODULE));
  const used = new Set();
  const visit = (node) => {
    if (ts.isImportDeclaration(node)) return;
    if (ts.isIdentifier(node)) {
      const parent = node.parent;
      const property = (ts.isPropertyAccessExpression(parent) && parent.name === node) ||
        ((ts.isPropertyAssignment(parent) || ts.isMethodDeclaration(parent)) && parent.name === node);
      if (!property) used.add(node.text);
    }
    ts.forEachChild(node, visit);
  };
  visit(file);
  const unused = MANIFEST.entry_imports.filter((name) => !used.has(name));
  assert.deepStrictEqual(unused, [], "the entry imports names its code no longer uses");
});

test("the bundle declares nothing of the modules but what the entry takes, strictly, just before it", () => {
  const script = text(SCRIPT_PATH);
  const entry = topLevelNames(ENTRY_MODULE, readWeb(ENTRY_MODULE));
  const allowed = new Set([...entry, ...MANIFEST.entry_imports]);
  const declared = topLevelNames("bundle.js", script);
  assert.deepStrictEqual(declared.filter((name) => !allowed.has(name)), [],
    "the bundle declares a module's name at its top level beyond the entry's imports");
  // The prelude's one declaration, opening a strict function, immediately before the entry part.
  const { ts, file } = parseScript("bundle.js", script);
  const statements = file.statements;
  const at = statements.findIndex((statement) => ts.isVariableStatement(statement) &&
    ts.isObjectBindingPattern(statement.declarationList.declarations[0].name));
  assert.ok(at > 0, "no prelude declaration in the bundle");
  const prelude = statements[at];
  assert.deepStrictEqual(prelude.declarationList.declarations[0].name.elements.map((element) => element.name.text).sort(),
    [...MANIFEST.entry_imports].sort());
  assert.ok(prelude.getText(file).includes('= (() => {\n"use strict";\n'), "the modules do not run in a strict function");
  const next = statements[at + 1].getText(file);
  assert.ok(next.startsWith('"use strict"'), `the entry part does not follow the prelude: ${next.slice(0, 80)}`);
  // The modules' own names stay inside it.
  for (const internal of ["SEARCH_FOLD_TABLE", "searchTokens", "__voiceEntryImports"]) {
    assert.ok(!declared.includes(internal), `${internal} is declared at the bundle's top level`);
  }
});


test("a position in the bundle maps back to the module's TypeScript source", () => {
  const lines = text(SCRIPT_PATH).split("\n");
  const needle = "function searchCombine(";
  const line = lines.findIndex((l) => l.includes(needle));
  assert.ok(line >= 0, `${needle} is not in the bundle`);
  const map = new SourceMap(JSON.parse(text(relativePath(MANIFEST.assets.script.map))));
  const found = map.findEntry(line, lines[line].indexOf(needle));
  const source = readWeb("src/core/search/language.ts");
  assert.equal(found.originalSource, "vibe-talk/web/src/core/search/language.ts");
  assert.equal(found.originalLine, source.slice(0, source.indexOf(needle)).split("\n").length - 1);
});

test("a module overlay whose text the module does not hold is refused, not built unchanged", async () => {
  await assert.rejects(moduleForTests("src/core/search/index.ts", {
    overlays: [{ file: "src/core/search/language.ts", find: "no such text anywhere", replace: "" }],
  }), /holds 0 times, not 1/);
  const patched = await moduleForTests("src/core/search/index.ts", {
    overlays: [{ file: "src/core/search/language.ts", find: "const SEARCH_MAX_UPSTREAM_QUERIES = 4;", replace: "const SEARCH_MAX_UPSTREAM_QUERIES = 1;" }],
  });
  const plan = patched.searchUpstreamPlan(patched.searchQueryParse("alpha OR bravo"));
  assert.equal(plan.scan, "too-many-alternatives", "the overlay did not reach the built module");
});

test("every handwritten module but the entry is TypeScript, so the strict and portable checks see all of them", () => {
  // Machine output may be JavaScript, with generated declarations beside it (the contract's
  // validators), as the plan allows; nothing written by hand may, but the entry module itself:
  // it is the former voice.js moved as JavaScript for the final entry, checked as it was, and
  // its strict TypeScript conversion is `#1523 voice-main-strict-ts`.
  const names = new Set(moduleSources().map(({ name }) => name));
  assert.ok(names.has(ENTRY_MODULE), "the entry module is not below web/src");
  const plain = moduleSources()
    .filter(({ name, generated }) => name !== ENTRY_MODULE && !name.endsWith(".ts") && !(generated && names.has(name.replace(/\.js$/, ".d.ts"))))
    .map(({ name }) => name);
  assert.deepStrictEqual(plain, [], "a module below web/src but the entry is not .ts, so tsconfig.core.json and tsconfig.web.json skip it");
  assert.ok(moduleSources().length > 0, "no module found, so this checks nothing");
});

test("`#624 voice-page-modularity`: every import under web/src goes the page's way, and no module says what the modules may not", () => {
  assert.deepStrictEqual(checkArchitecture(), [], "web/architecture.mjs finds the page's modules importing against their direction");
  // Every package the tree has is a row, and every row a package the tree has.
  const dirs = new Set(moduleSources().map(({ name }) => name.split("/").slice(1, -1).join("/"))
    .filter((dir) => dir !== ""));
  for (const name of Object.keys(PACKAGES)) assert.ok([...dirs].some((dir) => dir === name || dir.startsWith(`${name}/`)), `${name} is a row with no modules`);
});

test("`#624 voice-page-modularity`: the import checker fails closed on every wrong edge, however it is spelled", () => {
  // Each case: a copy of web/src with one file written into it, and the violation that must be found.
  const cases = [
    ["core/api/bad.ts", 'import { createWebPorts } from "../../platform/web/index.ts";\nexport const x = createWebPorts;\n',
      /core\/api may not import platform\/web/],
    ["core/api/bad.ts", 'import type { WebPorts } from "../../platform/web/index.ts";\nexport type X = WebPorts;\n',
      /core\/api may not import platform\/web/],
    ["core/search/bad.ts", 'export { createWebPorts as ports } from "../../platform/web/index.ts";\n',
      /core\/search may not import platform\/web/],
    ["core/search/bad.ts", 'export * from "../navigation/index.ts";\n', /core\/search may not import core\/navigation/],
    ["foundation/bad.ts", 'import { createApi } from "../core/api/index.ts";\nexport const y = createApi;\n',
      /foundation may not import core\/api/],
    ["ports/bad.ts", 'export type T = import("../core/api/index.ts").ServerApi;\n', /ports may not import core\/api/],
    ["app/bad.ts", 'export { createApi } from "../core/api/client.ts";\n', /only through core\/api\/index\.ts/],
    ["core/api/bad.ts", 'export const z = () => import("./client.ts");\n', /a dynamic import/],
    ["core/api/bad.ts", 'export const z = require("./client.ts");\n', /a require import/],
    ["core/api/bad.ts", 'import ajv from "ajv";\nexport const a = ajv;\n', /not a relative path/],
    ["core/api/bad.ts", 'import { gone } from "./nowhere.ts";\nexport const b = gone;\n', /no module under web\/src/],
    ["view/bad.ts", "export const c = 1;\n", /in no package/],
    // What a module says (`sayingsOf`): no `any` however it is written, no comment turning the
    // checker off in either kind of comment, no exported binding that can change.
    ["core/api/bad.ts", "export const d: any = 1;\n", /the type `any`/],
    ["core/api/bad.ts", "export const e = [] as Array<string | any>;\n", /the type `any`/],
    ["foundation/bad.ts", "// @ts-ignore\nexport const f: number = \"1\";\n", /turns type checking off/],
    ["foundation/bad.ts", "/* @ts-expect-error */\nexport const g: number = \"1\";\n", /turns type checking off/],
    ["view/dom/bad.ts", "// @ts-nocheck\nexport const h = 1;\n", /turns type checking off/],
    ["core/sync/bad.ts", "export let i = 0;\n", /an exported binding that can change/],
    ["core/sync/bad.ts", "let j = 0;\nexport { j as k };\n", /j is a let or var/],
    // The browser's capabilities, outside platform/web: as globals, and as properties of the global.
    ["view/dom/bad.ts", 'export const l = () => localStorage.getItem("x");\n', /the browser's localStorage/],
    ["view/composer/bad.ts", 'export const m = () => window.fetch("/");\n', /the browser's fetch/],
    ["view/dom/bad.ts", 'export const n = () => globalThis["WebSocket"];\n', /the browser's WebSocket/],
    ["core/call/bad.ts", "export const o = () => navigator.onLine;\n", /the browser's navigator/],
  ];
  for (const [file, text, wanted] of cases) {
    const copy = mkdtempSync(join(scratch, "architecture-"));
    cpSync(join(WEB, "src"), copy, { recursive: true });
    const path = join(copy, file);
    cpSync(join(WEB, "src", "foundation", "text.ts"), path); // makes the directory if it is new
    writeFileSync(path, text);
    const problems = checkArchitecture(copy);
    assert.ok(problems.some((problem) => wanted.test(problem)), `${file} (${text.trim()}) was not refused: ${JSON.stringify(problems)}`);
    rmSync(copy, { recursive: true, force: true });
  }
  // And none of those where they are allowed or are no use of the thing: platform/web wraps the
  // browser; a directive or a name in a string, a property of that name, a type of it are none.
  for (const [file, text] of [
    ["platform/web/fine.ts", 'export const p = () => fetch("/");\nexport const q = () => window.localStorage;\n'],
    ["view/dom/fine.ts", 'export const r = "@ts-ignore localStorage";\nexport const s = (x: { fetch: number }) => x.fetch;\n' +
      "export type T = typeof fetch;\nlet u = 0;\nexport const v = () => (u += 1);\n"],
  ]) {
    const copy = mkdtempSync(join(scratch, "architecture-"));
    cpSync(join(WEB, "src"), copy, { recursive: true });
    writeFileSync(join(copy, file), text);
    const problems = checkArchitecture(copy).filter((problem) => problem.startsWith(file));
    assert.deepStrictEqual(problems, [], `${file} was refused`);
    rmSync(copy, { recursive: true, force: true });
  }
  // A cycle, even inside one package and through its own index.
  const copy = mkdtempSync(join(scratch, "architecture-"));
  cpSync(join(WEB, "src"), copy, { recursive: true });
  writeFileSync(join(copy, "foundation", "text.ts"), readFileSync(join(WEB, "src", "foundation", "text.ts"), "utf8") +
    'import { glyphEm } from "./index.ts";\nexport const again = glyphEm;\n');
  assert.ok(checkArchitecture(copy).some((problem) => /a cycle between files: .*foundation\/text\.ts/.test(problem)),
    "a cycle through foundation/index.ts was not refused");
  rmSync(copy, { recursive: true, force: true });
});

test("`#2059 vibe-talk-ui-latency-architecture-review`: the kept import graph maps packages, keeps JSDoc type refs out of the edges, and refuses a wrong edge", () => {
  assert.deepStrictEqual(packageOf("view/channel/rows.ts"), "view/channel");
  assert.deepStrictEqual(packageOf("core/sync/poll.ts"), "core/sync");
  const found = specifiersOf('import { x } from "./a.ts";\n/** @type {import("./b.ts").T} */\nexport const y = x;\n');
  assert.deepStrictEqual(found.edges, ["./a.ts"], "a JSDoc type ref became an import edge");
  assert.deepStrictEqual(found.jsdoc, ["./b.ts"], "a JSDoc type ref was not counted separately");
  const copy = mkdtempSync(join(scratch, "import-graph-"));
  cpSync(join(WEB, "src"), copy, { recursive: true });
  const clean = summarize(buildGraph(copy));
  assert.deepStrictEqual(clean.violations, [], "the clean tree gained a violation in the kept graph");
  assert.deepStrictEqual(clean.cycles, [], "the clean tree gained a cycle in the kept graph");
  writeFileSync(join(copy, "core", "api", "bad.ts"),
    'import { createWebPorts } from "../../platform/web/index.ts";\nexport const x = createWebPorts;\n');
  const dirty = summarize(buildGraph(copy));
  assert.ok(dirty.violations.some((v) => /core\/api may not import platform\/web/.test(v)),
    `a wrong-direction import was not refused: ${JSON.stringify(dirty.violations)}`);
  rmSync(copy, { recursive: true, force: true });
});

test("`#3235`: the page makes no automatic call to a chat service's domains", () => {
  // The client talks to vibe-talk alone. A permalink the reader clicks is
  // theirs to open, and the server builds it; nothing the page loads by
  // itself may name Slack or Discord. Sources rather than the bundle, so a
  // failure names the file that grew the call.
  const domains = /slack\.com|slack-edge|discord\.com|discordapp|discord\.gg|cdn\.discord/i;
  const offenders = [];
  for (const { name, text: source } of moduleSources()) {
    if (domains.test(source)) offenders.push(name);
  }
  if (domains.test(readWeb(SHELL))) offenders.push(SHELL);
  assert.deepStrictEqual(offenders, [],
    "a chat service's domain is in the page; route it through the vibe-talk server");
  // And every request the bundle can make is same-origin: no absolute
  // http(s) or protocol-relative URL stands in it outside a namespace.
  const bundle = text(SCRIPT_PATH);
  const absolute = [...bundle.matchAll(/https?:\/\/[A-Za-z0-9.-]+/g)].map((m) => m[0])
    .filter((url) => !url.includes("www.w3.org"));
  assert.deepStrictEqual(absolute, [], "the bundle names another origin");
});
