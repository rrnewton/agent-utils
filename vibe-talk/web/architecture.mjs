// The page's import directions, checked (`#624 voice-page-modularity`, plan §3 "enforced import
// boundaries"). Every module under web/src belongs to one package; a package may import only the
// packages its row below names, and another package only through that package's index.ts. Every
// import is a relative path to a file that exists, read by the pinned TypeScript parser, so a
// type-only import, a re-export and an alias are edges like any other; dynamic imports, require
// and bare package names are refused outright, and so is a cycle between files. It fails closed:
// a module in a directory no row names is itself a violation, so a new package cannot escape by
// being new.
//
// It holds what the modules say as well as what they import (plan §3, "type-check ownership as
// well as imports"). In every handwritten module: no `any`, no comment that turns the checker off
// (@ts-nocheck, @ts-ignore, @ts-expect-error), and no exported binding another module could see
// change. And outside the browser's implementation of the ports and the entry module, none of the
// browser's own capabilities (`PLATFORM_GLOBALS`): the network, storage and the audio hardware
// reach a module through its ports. The core is held to that by its library as well
// (tsconfig.core.json); views have the DOM, and are held to it here.
//
// It also holds the credential captures' wiring (`#3469 system-messages-page`, `checkCaptureWiring`
// below): a dependency a module makes optional, defaulting it to a capture that always stands, is
// only a check at all when production really reaches it, and Discuss shipped with nobody reaching
// its panel. Every optional capture must therefore be written out at every construction of the
// factory that takes it, and must trace back through the forwards to the page's own capture.
//
//   node web/architecture.mjs [--src DIR]     prints every violation; exits 1 if there is one
//
// Run by `make -C vibe-talk typecheck` and by tests/js/page_build.test.mjs.

import { existsSync, readFileSync, readdirSync, statSync } from "node:fs";
import { dirname, join, relative, resolve, sep } from "node:path";
import { fileURLToPath } from "node:url";

import { WEB } from "./page_sources.mjs";
import { loadTool } from "./build.mjs";

/** The portable foundations every layer above may use. */
const BASE = ["contract", "foundation", "ports"];

/**
 * Each package, and the packages it may import. The plan's direction, bottom up: the contract,
 * foundations and ports import no layer above them; core services take only those (a core
 * package's use of another core package is named here when it is wanted, never by default);
 * the browser's implementation of the ports takes the same; the presentation packages (present/*:
 * how the page words and arranges what it shows, with no DOM, for any front end) take the same and
 * the core packages they present, and the views take them, never the other way; the entry module's
 * imports are the one composition point, and take anything the composition root names.
 */
export const PACKAGES = Object.freeze({
  contract: [],
  foundation: [],
  ports: [],
  "core/annotations": BASE,
  "core/api": BASE,
  "core/call": BASE,
  // `#1886` part A: the channel store must know a transcript message to
  // keep it out of the raw feed, so it names the transcripts core.
  "core/channels": [...BASE, "core/transcripts"],
  // `#2153`: the UI-state record keeps the open transcript day's place,
  // so it names the transcripts core for the place's shape and check.
  "core/navigation": [...BASE, "core/transcripts"],
  "core/outbox": BASE,
  "core/search": BASE,
  "core/transcripts": BASE,
  "core/settings": BASE,
  "core/speech": BASE,
  // The streams are transports to the same server (`#3469` review), so they
  // capture core/api's credential session rather than keeping a second one.
  "core/sync": [...BASE, "core/api"],
  "platform/web": BASE,
  "present/call": BASE,
  "present/notices": [...BASE, "core/api", "present/time"],
  "present/rows": [...BASE, "core/channels", "present/time"],
  "present/settings": [...BASE, "core/outbox", "core/settings", "present/notices", "present/rows", "present/time"],
  "present/time": BASE,
  "view/channel": [...BASE, "view/dom", "core/annotations", "core/channels", "core/transcripts", "present/rows", "present/time", "present/notices"],
  "view/composer": [...BASE, "view/dom"],
  "view/voice": [...BASE, "view/dom", "view/channel", "view/composer", "core/api", "core/call", "core/settings", "core/speech", "present/call", "present/notices", "present/rows", "present/time"],
  "view/dom": BASE,
  "view/catchup": [...BASE, "view/dom", "view/composer"],
  "view/documents": [...BASE, "view/dom"],
  // core/channels for the system stamp alone (`#3469`): which traffic is this
  // server's own is the channel store's question, and a transcript reference
  // to it must say so in the same words.
  "view/transcript": [...BASE, "view/dom", "core/channels", "core/transcripts", "present/time"],
  "view/shell": [...BASE, "view/dom"],
  "view/settings": [...BASE, "view/dom", "core/channels", "core/navigation", "core/outbox", "core/settings", "present/notices", "present/settings"],
  // The composition root (`#624 voice-page-modularity`, step 17): it alone may name every
  // layer at once — the browser's ports, every core and present package, and every view —
  // because wiring them in order is its whole job. Since the final entry step
  // (`#624`) this row is the entry's boundary: app/main.js is where the platform's own
  // capabilities are wired into the ports, so `app` names them as platform/web does.
  app: [
    ...BASE,
    "core/annotations", "core/api", "core/call", "core/channels", "core/navigation",
    "core/outbox", "core/search", "core/settings", "core/speech", "core/sync",
    "platform/web",
    "present/call", "present/notices", "present/rows", "present/settings", "present/time",
    "view/channel", "view/composer", "view/dom", "view/settings", "view/shell", "view/voice", "view/documents", "view/catchup", "view/transcript", "core/transcripts",
  ],
});

/**
 * The browser capabilities that are web/src/platform/web's to wrap, as the ports declare them: what no
 * other package names, as a global or as a property of `window`, `self` or `globalThis`. A view
 * that needs one takes the port, as the core does.
 */
export const PLATFORM_GLOBALS = Object.freeze([
  "fetch", "XMLHttpRequest", "WebSocket", "EventSource", "localStorage", "sessionStorage", "indexedDB",
  "caches", "navigator", "AudioContext", "webkitAudioContext", "Audio", "MediaRecorder", "speechSynthesis",
  "SpeechSynthesisUtterance", "Notification",
]);
/** The packages that may name `PLATFORM_GLOBALS`. */
const PLATFORM_PACKAGES = new Set(["platform/web"]);
/**
 * The one file outside platform/web that may name them: the entry (`app/main.js`, the former
 * voice.js), which wires the browser's own capabilities into the ports at the composition
 * root. The other app/*.ts modules are held to the ports like every other module. main.js is
 * parsed as JavaScript, so the no-`any` rule does not see its JSDoc casts: that is the
 * entry's strict-conversion debt, `#1523 voice-main-strict-ts`.
 */
const PLATFORM_FILES = new Set(["app/main.js"]);
/** The objects whose properties are globals. */
const GLOBAL_OBJECTS = new Set(["window", "self", "globalThis"]);

/**
 * One module, read by the pinned TypeScript parser, with its parents set. `checkArchitecture`
 * parses each module once and hands that reading to everything it judges the module for, because
 * the entry alone is most of the page and the page-build suite copies the whole tree for each of
 * its wrong edges in turn.
 */
function parseModule(ts, file, text) {
  return ts.createSourceFile(file, text, ts.ScriptTarget.Latest, true,
    file.endsWith(".ts") ? ts.ScriptKind.TS : ts.ScriptKind.JS);
}

/**
 * What one handwritten module says that the page's modules do not: `{ line, what }` for each `any`,
 * each comment turning the checker off, each exported binding that can change, and, unless the
 * module is allowed them, each use of a `PLATFORM_GLOBALS` capability.
 */
function sayingsOf(ts, file, text, platformAllowed, source = parseModule(ts, file, text)) {
  const found = [];
  const at = (pos) => source.getLineAndCharacterOfPosition(pos).line + 1;
  // Every comment, wherever it sits: the scanner, not a pattern, so a directive inside a string is not one.
  const scanner = ts.createScanner(ts.ScriptTarget.Latest, false, source.languageVariant, text);
  for (let kind = scanner.scan(); kind !== ts.SyntaxKind.EndOfFileToken; kind = scanner.scan()) {
    if ((kind === ts.SyntaxKind.SingleLineCommentTrivia || kind === ts.SyntaxKind.MultiLineCommentTrivia) &&
        /@ts-(?:nocheck|ignore|expect-error)\b/.test(scanner.getTokenText())) {
      found.push({ line: at(scanner.getTokenStart()), what: `a comment that turns type checking off (${scanner.getTokenText().trim().slice(0, 40)})` });
    }
  }
  const mutable = new Set();
  for (const statement of source.statements) {
    if (ts.isVariableStatement(statement) && !(statement.declarationList.flags & ts.NodeFlags.Const)) {
      for (const declaration of statement.declarationList.declarations) {
        if (ts.isIdentifier(declaration.name)) mutable.add(declaration.name.text);
      }
      if (statement.modifiers?.some((modifier) => modifier.kind === ts.SyntaxKind.ExportKeyword)) {
        found.push({ line: at(statement.getStart(source)), what: "an exported binding that can change (export let or var)" });
      }
    }
  }
  const visit = (node) => {
    if (!platformAllowed && ts.isElementAccessExpression(node) && ts.isIdentifier(node.expression) &&
        GLOBAL_OBJECTS.has(node.expression.text) && ts.isStringLiteralLike(node.argumentExpression) &&
        PLATFORM_GLOBALS.includes(node.argumentExpression.text)) {
      found.push({ line: at(node.getStart(source)), what: `the browser's ${node.argumentExpression.text}, which reaches a module through its port (web/src/ports)` });
    }
    if (node.kind === ts.SyntaxKind.AnyKeyword) {
      found.push({ line: at(node.getStart(source)), what: "the type `any`" });
    } else if (ts.isExportDeclaration(node) && !node.moduleSpecifier && node.exportClause && ts.isNamedExports(node.exportClause)) {
      for (const element of node.exportClause.elements) {
        const local = (element.propertyName ?? element.name).text;
        if (mutable.has(local)) found.push({ line: at(element.getStart(source)), what: `an exported binding that can change (${local} is a let or var)` });
      }
    } else if (!platformAllowed && ts.isIdentifier(node) && PLATFORM_GLOBALS.includes(node.text)) {
      const parent = node.parent;
      const named = ts.isPropertyAccessExpression(parent) && parent.name === node;
      const onGlobal = named && ts.isIdentifier(parent.expression) && GLOBAL_OBJECTS.has(parent.expression.text);
      const declared = (ts.isPropertySignature(parent) || ts.isPropertyDeclaration(parent) || ts.isMethodSignature(parent) ||
        ts.isMethodDeclaration(parent) || ts.isPropertyAssignment(parent) || ts.isBindingElement(parent) ||
        ts.isParameter(parent) || ts.isVariableDeclaration(parent) || ts.isImportSpecifier(parent) ||
        ts.isExportSpecifier(parent)) && parent.name === node;
      // A type of that name is no use of the capability: `typeof fetch` or a parameter typed `Audio`.
      const typeOnly = ts.isTypeReferenceNode(parent) || ts.isTypeQueryNode(parent) || ts.isQualifiedName(parent);
      if ((!named && !declared && !typeOnly) || onGlobal) {
        found.push({ line: at(node.getStart(source)), what: `the browser's ${node.text}, which reaches a module through its port (web/src/ports)` });
      }
    }
    ts.forEachChild(node, visit);
  };
  visit(source);
  return found;
}

/** The package `file` (relative to src, with "/") belongs to: the longest row that contains it, or null. */
function packageOf(file) {
  let best = null;
  for (const name of Object.keys(PACKAGES)) {
    if ((file === name || file.startsWith(`${name}/`)) && (best === null || name.length > best.length)) best = name;
  }
  return best;
}

/** Every module file below `dir`, relative to it, with "/". */
function modulesBelow(dir, root = dir) {
  const out = [];
  for (const name of readdirSync(dir).sort()) {
    const path = join(dir, name);
    if (statSync(path).isDirectory()) out.push(...modulesBelow(path, root));
    else if (/\.(ts|js|mjs)$/.test(name)) out.push(relative(root, path).split(sep).join("/"));
  }
  return out;
}

/**
 * Every import edge in one module: `{ specifier, line, kind }`, where kind is "static" (an import,
 * an export ... from, an import type, an `import("x")` type) or a refused form ("dynamic",
 * "require", "import-equals").
 */
function importsOf(ts, file, text, source = parseModule(ts, file, text)) {
  const edges = [];
  const at = (node) => source.getLineAndCharacterOfPosition(node.getStart(source)).line + 1;
  const visit = (node) => {
    if ((ts.isImportDeclaration(node) || ts.isExportDeclaration(node)) && node.moduleSpecifier &&
        ts.isStringLiteral(node.moduleSpecifier)) {
      edges.push({ specifier: node.moduleSpecifier.text, line: at(node), kind: "static" });
    } else if (ts.isImportEqualsDeclaration(node)) {
      edges.push({ specifier: node.moduleReference.getText(source), line: at(node), kind: "import-equals" });
    } else if (ts.isImportTypeNode(node) && ts.isLiteralTypeNode(node.argument) && ts.isStringLiteral(node.argument.literal)) {
      edges.push({ specifier: node.argument.literal.text, line: at(node), kind: "static" });
    } else if (ts.isCallExpression(node)) {
      if (node.expression.kind === ts.SyntaxKind.ImportKeyword) {
        edges.push({ specifier: node.arguments[0] ? node.arguments[0].getText(source) : "", line: at(node), kind: "dynamic" });
      } else if (ts.isIdentifier(node.expression) && node.expression.text === "require") {
        edges.push({ specifier: node.arguments[0] ? node.arguments[0].getText(source) : "", line: at(node), kind: "require" });
      }
    }
    ts.forEachChild(node, visit);
  };
  visit(source);
  return edges;
}

/**
 * The credential wiring under `src`, judged whole (`#3469 system-messages-page`): the dependency
 * types that make a capture optional, the factories that take them, every production construction
 * of those factories, and a problem for each capture production doesn't really reach.
 *
 * A module makes its capture optional so its tests can leave it out, and defaults it to a closure
 * that always stands, or to a credential session of its own. That trade is only safe while every
 * real construction hands the page's capture in, and nothing held that half: the Discuss panel's
 * checks were dead code in production because its view didn't forward the dependency, which no
 * reading of the panel itself could show. So this
 * reads the constructions instead, and it fails closed at each step. A type with no factory is a
 * problem rather than a skip, a factory nothing calls is one too, and a construction must be an
 * object literal with the capture written out in one of the shapes below. Whoever introduces a new
 * shape can teach the checker, which is a smaller cost than another owner that never got wired.
 *
 * The honest limits are worth saying plainly. Constructions match by name, resolved through each
 * file's imports and the re-exports behind them — an import alias, a renamed re-export behind an
 * `export *` barrel, a namespace member however the re-export renamed it, a namespace behind any
 * number of those hops or nested under another namespace, and a default export in either spelling
 * are each judged as the factory they name, a namespace the default carries included. What walks
 * past is anything whose identity a value settles rather than the syntax at the call: a factory
 * or a namespace handed around as a value, however it travelled — a local alias or a destructure
 * of either, one passed, returned or stored, `(0, make)({})`, `make.call(null, {})` — and a
 * member whose name isn't statically written there, by a key, a concatenation or a template
 * substitution. That's the price of reading syntax rather than running a type checker over it,
 * and the checker doesn't track values to chase it. The other direction fails closed
 * instead, since a parameter that shadows an imported alias is judged as the factory it shadows,
 * exactly as a bare factory name always was. This also doesn't prove the module asks a capture it
 * received in the right places, and it deliberately leaves required captures to the type checker,
 * which already refuses a construction that omits one.
 */
function captureWiringOf(src, ts, parsed = null) {
  const problems = [];
  const modules = new Map();
  const visit = (node, fn) => { fn(node); ts.forEachChild(node, (child) => visit(child, fn)); };
  for (const file of parsed ? parsed.keys() : modulesBelow(src)) {
    const source = parsed?.get(file) ?? parseModule(ts, file, readFileSync(join(src, file), "utf8"));
    modules.set(file, {
      file, source, types: new Map(), imports: new Map(), namespaces: new Map(),
      line: (node) => source.getLineAndCharacterOfPosition(node.getStart(source)).line + 1,
    });
  }
  const targetOf = (module, specifier) => specifier.startsWith(".")
    ? modules.get(relative(src, resolve(dirname(join(src, module.file)), specifier)).split(sep).join("/"))
    : undefined;

  // 1. The dependency types, each file's own kept apart from every other's. An optional
  // `captureCredential` or `captureCredentialAct` is one; an optional `credential` counts only where its type names the
  // session, because core/outbox has a `credential` that means the token itself. Type literals
  // under an alias and a capture inherited through `extends` are read as interfaces are, since
  // spelling a dependency type differently shouldn't take it out of the check.
  const mentionsSession = (type) => {
    let found = false;
    if (type) visit(type, (node) => {
      if (ts.isTypeReferenceNode(node)) {
        found ||= (ts.isIdentifier(node.typeName) ? node.typeName.text : node.typeName.right.text) === "CredentialSession";
      }
    });
    return found;
  };
  for (const module of modules.values()) {
    for (const statement of module.source.statements) {
      if (!ts.isImportDeclaration(statement) || !statement.importClause ||
          !ts.isStringLiteral(statement.moduleSpecifier)) continue;
      const target = targetOf(module, statement.moduleSpecifier.text);
      if (!target) continue;
      // A default import names the target's `default` export (`#3469`), alone or beside named
      // bindings and a namespace; reading only the named bindings left all three unjudged.
      if (statement.importClause.name) {
        module.imports.set(statement.importClause.name.text, { target, imported: "default" });
      }
      const bindings = statement.importClause.namedBindings;
      if (!bindings) continue;
      if (ts.isNamespaceImport(bindings)) module.namespaces.set(bindings.name.text, target);
      else for (const element of bindings.elements) {
        module.imports.set(element.name.text, { target, imported: (element.propertyName ?? element.name).text });
      }
    }
    visit(module.source, (node) => {
      const literal = ts.isTypeAliasDeclaration(node) && ts.isTypeLiteralNode(node.type) ? node.type : null;
      if (!ts.isInterfaceDeclaration(node) && !literal) return;
      // Declarations of one name in one file are one type, as the language merges them.
      let record = module.types.get(node.name.text);
      if (!record) {
        record = { file: module.file, name: node.name.text, line: module.line(node),
          own: new Map(), heritage: [], ancestors: new Set(), members: null, optional: [] };
        module.types.set(record.name, record);
      }
      for (const member of (literal ?? node).members) {
        if (!ts.isMethodSignature(member) && !ts.isPropertySignature(member)) continue;
        const name = member.name?.text;
        if (name === "captureCredential" || name === "captureCredentialAct" ||
            (name === "credential" && mentionsSession(member.type))) {
          record.own.set(name, { optional: Boolean(member.questionToken) });
        }
      }
      for (const clause of node.heritageClauses ?? []) {
        if (clause.token !== ts.SyntaxKind.ExtendsKeyword) continue;
        for (const type of clause.types) {
          if (ts.isIdentifier(type.expression)) record.heritage.push({ name: type.expression.text });
          else if (ts.isPropertyAccessExpression(type.expression) && ts.isIdentifier(type.expression.expression)) {
            record.heritage.push({ name: type.expression.name.text, namespace: type.expression.expression.text });
          }
        }
      }
    });
  }

  // Which type a name means where it stands: the file's own first, then what the file imported,
  // through the re-exports of an index. Global name matching won't do here. `GatheringDependencies`
  // and `ServerSearchDependencies` each exist in core/search and in view/channel, and the view's
  // server search forwards its capture to the core's factories, so a name resolved globally would
  // read that forward as a factory forwarding to itself.
  const exportedType = (module, name, seen = new Set()) => {
    if (!module || seen.has(`${module.file}:${name}`)) return undefined;
    seen.add(`${module.file}:${name}`);
    if (module.types.has(name)) return module.types.get(name);
    for (const statement of module.source.statements) {
      if (!ts.isExportDeclaration(statement)) continue;
      const named = statement.exportClause && ts.isNamedExports(statement.exportClause)
        ? statement.exportClause.elements : null;
      if (statement.moduleSpecifier && ts.isStringLiteral(statement.moduleSpecifier)) {
        const target = targetOf(module, statement.moduleSpecifier.text);
        if (!statement.exportClause) {
          const found = exportedType(target, name, seen);
          if (found) return found;
        } else for (const element of named ?? []) {
          if (element.name.text === name) return exportedType(target, (element.propertyName ?? element.name).text, seen);
        }
      } else for (const element of named ?? []) {
        if (element.name.text === name) return resolveType(module, (element.propertyName ?? element.name).text, seen);
      }
    }
    return undefined;
  };
  const resolveType = (module, name, seen = new Set()) => {
    if (module.types.has(name)) return module.types.get(name);
    const imported = module.imports.get(name);
    return imported ? exportedType(imported.target, imported.imported, seen) : undefined;
  };
  const resolveRef = (module, ref) => ref.namespace
    ? exportedType(module.namespaces.get(ref.namespace), ref.name)
    : resolveType(module, ref.name);
  const effective = (record, seen = new Set()) => {
    if (record.members) return record.members;
    if (seen.has(record)) return new Map();
    seen.add(record);
    const members = new Map();
    for (const ref of record.heritage) {
      const parent = resolveRef(modules.get(record.file), ref);
      if (!parent) continue;
      for (const [name, member] of effective(parent, seen)) members.set(name, member);
      record.ancestors.add(parent);
      for (const ancestor of parent.ancestors) record.ancestors.add(ancestor);
    }
    for (const [name, member] of record.own) members.set(name, member);
    record.members = members;
    return members;
  };
  const interfaces = [];
  for (const module of modules.values()) {
    for (const record of module.types.values()) {
      record.optional = [...effective(record)].filter(([, member]) => member.optional).map(([name]) => name);
      if (record.optional.length > 0) interfaces.push(record);
    }
  }

  /** An expression with the spellings that change nothing taken off: parentheses, `as`, `satisfies`, `!`. */
  const unwrap = (node) => {
    while (node && (ts.isParenthesizedExpression(node) || ts.isAsExpression(node) ||
        ts.isSatisfiesExpression(node) || ts.isTypeAssertionExpression(node) ||
        ts.isNonNullExpression(node))) node = node.expression;
    return node;
  };

  // 2. The factory for each type: a function with a parameter of that type, by the parameter's own
  // index, because `createApi` takes its dependencies second. Only a type the parameter stands for
  // whole counts, through parentheses, an intersection or a union; a callback that would receive
  // the dependencies is no factory. Every interface in the tree lives beside its single factory
  // today, but a factory in another file is found through that file's imports all the same.
  const typesOfParameter = (module, parameter) => {
    const found = [];
    const read = (type) => {
      if (!type) return;
      if (ts.isParenthesizedTypeNode(type)) read(type.type);
      else if (ts.isIntersectionTypeNode(type) || ts.isUnionTypeNode(type)) type.types.forEach(read);
      else if (ts.isTypeReferenceNode(type)) {
        const ref = ts.isIdentifier(type.typeName) ? { name: type.typeName.text }
          : { name: type.typeName.right.text, namespace: ts.isIdentifier(type.typeName.left) ? type.typeName.left.text : null };
        const record = ref.namespace === null ? undefined : resolveRef(module, ref);
        if (record && !found.includes(record)) found.push(record);
      }
    };
    read(parameter.type);
    return found;
  };
  const nameOfFunction = (node) => {
    if (ts.isConstructorDeclaration(node)) return node.parent.name?.text ?? null;
    if (node.name && (ts.isIdentifier(node.name) || ts.isStringLiteral(node.name))) return node.name.text;
    const parent = node.parent;
    if (ts.isVariableDeclaration(parent) && ts.isIdentifier(parent.name)) return parent.name.text;
    if (ts.isPropertyAssignment(parent) && (ts.isIdentifier(parent.name) || ts.isStringLiteral(parent.name))) return parent.name.text;
    if (ts.isBinaryExpression(parent) && parent.operatorToken.kind === ts.SyntaxKind.EqualsToken) {
      if (ts.isIdentifier(parent.left)) return parent.left.text;
      if (ts.isPropertyAccessExpression(parent.left)) return parent.left.name.text;
    }
    return null;
  };
  const factories = [];
  for (const module of modules.values()) {
    visit(module.source, (node) => {
      const fn = ts.isFunctionDeclaration(node) || ts.isFunctionExpression(node) || ts.isArrowFunction(node) ||
        ts.isMethodDeclaration(node) || ts.isConstructorDeclaration(node);
      if (!fn || !node.body) return;
      node.parameters.forEach((parameter, index) => {
        for (const type of typesOfParameter(module, parameter)) {
          if (type.optional.length === 0) continue;
          const factory = { id: factories.length, node, module, file: module.file, line: module.line(node),
            name: nameOfFunction(node), parameter, index, type, calls: [], ambiguous: false, judged: new Map() };
          factories.push(factory);
          if (!factory.name) {
            problems.push(`${factory.file}:${factory.line}: a factory taking ${type.name} has no name this checker can find its constructions by; give it one, or teach web/architecture.mjs the shape`);
          }
        }
      });
    });
  }
  const byName = new Map();
  for (const factory of factories) {
    if (factory.name) byName.set(factory.name, [...(byName.get(factory.name) ?? []), factory]);
  }
  for (const [name, group] of byName) {
    // One function taking an intersection is one factory with two types; two functions are two.
    if (new Set(group.map((factory) => factory.node)).size < 2) continue;
    group.forEach((factory) => { factory.ambiguous = true; });
    problems.push(`${group[0].file}:${group[0].line}: ${name} names more than one factory taking an optional capture (${group.map((f) => `${f.file}:${f.line}`).join(", ")}), so a construction can't be told to the factory it builds; rename one`);
  }
  for (const record of interfaces) {
    // A factory for a type that extends this one constructs it too, and its calls are judged for
    // the inherited capture, so that factory answers for both.
    if (!factories.some((factory) => factory.type === record || factory.type.ancestors.has(record))) {
      problems.push(`${record.file}:${record.line}: ${record.name} makes ${record.optional.join(" and ")} optional, but no function under web/src takes it, so nothing proves production reaches that capture`);
    }
  }

  // 3. Every construction, matched by the factory its callee names. The search owners arrive
  // through `deps.factories.createGathering` and its neighbours, so requiring a bare name would
  // miss exactly the constructions a reader is least likely to check by hand, and a bare name
  // resolves through the file's own imports first (`#3469`): an import alias isn't adversarial
  // code, it's the spelling somebody reaches for at a name collision, which is exactly when a
  // second construction appears beside the first. A re-export's alias resolves the same way, so
  // an index that renames a factory doesn't take its constructions out of the check either.
  const hasModifier = (node, kind) => node.modifiers?.some((one) => one.kind === kind);
  // What an exported name means in the module that exports it, or null where the module doesn't
  // export that name at all — the answer a star barrel needs, since only one of its targets may
  // hold the name and giving up on the first star is what left a renamed re-export behind an
  // index unjudged (`#3469`). Explicit exports answer before stars, as the language has it, and
  // a star never carries a default. `exportedType` above follows a star for types the same way.
  const exportedName = (module, name, seen = new Set()) => {
    if (!module || seen.has(`${module.file}:${name}`)) return null;
    seen.add(`${module.file}:${name}`);
    const local = (held) => {
      const imported = module.imports.get(held);
      return imported ? exportedName(imported.target, imported.imported, new Set(seen)) ?? imported.imported : held;
    };
    for (const statement of module.source.statements) {
      if (name === "default" && ts.isExportAssignment(statement) && !statement.isExportEquals) {
        const expression = unwrap(statement.expression);
        return ts.isIdentifier(expression) ? local(expression.text) : null;
      }
      if (!ts.isExportDeclaration(statement)) continue;
      const elements = statement.exportClause && ts.isNamedExports(statement.exportClause)
        ? statement.exportClause.elements : [];
      const element = elements.find((one) => one.name.text === name);
      if (!element) continue;
      const held = (element.propertyName ?? element.name).text;
      if (statement.moduleSpecifier && ts.isStringLiteral(statement.moduleSpecifier)) {
        return exportedName(targetOf(module, statement.moduleSpecifier.text), held, new Set(seen)) ?? held;
      }
      return local(held);
    }
    // A declaration the module exports itself. A named default function is its `default` export
    // alone, not a named one, so the default modifier decides which name it answers for.
    for (const statement of module.source.statements) {
      if (!hasModifier(statement, ts.SyntaxKind.ExportKeyword)) continue;
      if (ts.isFunctionDeclaration(statement) || ts.isClassDeclaration(statement)) {
        if (!statement.name) continue;
        const answers = hasModifier(statement, ts.SyntaxKind.DefaultKeyword) ? "default" : statement.name.text;
        if (answers === name) return statement.name.text;
      } else if (ts.isVariableStatement(statement)) {
        for (const declaration of statement.declarationList.declarations) {
          if (ts.isIdentifier(declaration.name) && declaration.name.text === name) return name;
        }
      } else if ((ts.isInterfaceDeclaration(statement) || ts.isTypeAliasDeclaration(statement) ||
          ts.isEnumDeclaration(statement)) && statement.name.text === name) return name;
    }
    if (name === "default") return null;
    for (const statement of module.source.statements) {
      if (!ts.isExportDeclaration(statement) || statement.exportClause ||
          !statement.moduleSpecifier || !ts.isStringLiteral(statement.moduleSpecifier)) continue;
      const found = exportedName(targetOf(module, statement.moduleSpecifier.text), name, new Set(seen));
      if (found) return found;
    }
    return null;
  };
  const originalName = (module, name) => exportedName(module, name) ?? name;
  // Whether a binding name binds `name`, through the patterns a destructure nests.
  const bindsName = (nameNode, name) => ts.isIdentifier(nameNode) ? nameNode.text === name
    : nameNode.elements.some((one) => !ts.isOmittedExpression(one) && bindsName(one.name, name));
  // The module an exported namespace name stands for, recursing the way `exportedName` does
  // (`#3469` fca3 delta review). Taking one hop here while names took any number let a namespace
  // behind an `export *` barrel, or renamed by a named re-export, walk past beside a wired first
  // construction — exactly the index-file evolution that produces a second construction. Explicit
  // exports answer before stars, a local export of an imported namespace keeps it, an explicit
  // export that isn't a namespace shadows a star behind it, and a cycle terminates on `seen`.
  // Defaults answer the way `exportedName` has them (5e35 delta review): an export assignment of
  // a namespace is that namespace, a named default declaration answers for `default` alone
  // rather than shadowing a real namespace of its name behind a star, and a star never carries
  // a default.
  const exportedNamespace = (module, name, seen = new Set()) => {
    if (!module || seen.has(`${module.file}:${name}`)) return undefined;
    seen.add(`${module.file}:${name}`);
    const local = (held) => {
      const direct = module.namespaces.get(held);
      if (direct) return direct;
      const imported = module.imports.get(held);
      return imported ? exportedNamespace(imported.target, imported.imported, new Set(seen)) : undefined;
    };
    for (const statement of module.source.statements) {
      if (name === "default" && ts.isExportAssignment(statement) && !statement.isExportEquals) {
        const expression = unwrap(statement.expression);
        return ts.isIdentifier(expression) ? local(expression.text) : undefined;
      }
      if (!ts.isExportDeclaration(statement)) continue;
      const from = statement.moduleSpecifier && ts.isStringLiteral(statement.moduleSpecifier)
        ? targetOf(module, statement.moduleSpecifier.text) : undefined;
      if (statement.exportClause && ts.isNamespaceExport(statement.exportClause)) {
        if (statement.exportClause.name.text === name) return from;
        continue;
      }
      const elements = statement.exportClause && ts.isNamedExports(statement.exportClause)
        ? statement.exportClause.elements : [];
      const element = elements.find((one) => one.name.text === name);
      if (!element) continue;
      const held = (element.propertyName ?? element.name).text;
      if (from) return exportedNamespace(from, held, new Set(seen));
      return local(held);
    }
    // A declaration the module exports itself under this name isn't a namespace, and it shadows
    // whatever a star behind it holds — a destructured binding and a `namespace` declaration
    // included, since both compile beside the star and both used to leave it answering.
    for (const statement of module.source.statements) {
      if (!hasModifier(statement, ts.SyntaxKind.ExportKeyword)) continue;
      if (ts.isFunctionDeclaration(statement) || ts.isClassDeclaration(statement)) {
        const answers = hasModifier(statement, ts.SyntaxKind.DefaultKeyword) ? "default" : statement.name?.text;
        if (answers === name) return undefined;
      } else if ((ts.isInterfaceDeclaration(statement) || ts.isTypeAliasDeclaration(statement) ||
          ts.isEnumDeclaration(statement) || ts.isModuleDeclaration(statement)) &&
          statement.name?.text === name) return undefined;
      if (ts.isVariableStatement(statement) && statement.declarationList.declarations
          .some((one) => bindsName(one.name, name))) return undefined;
    }
    if (name === "default") return undefined;
    for (const statement of module.source.statements) {
      if (!ts.isExportDeclaration(statement) || statement.exportClause ||
          !statement.moduleSpecifier || !ts.isStringLiteral(statement.moduleSpecifier)) continue;
      const found = exportedNamespace(targetOf(module, statement.moduleSpecifier.text), name, new Set(seen));
      if (found) return found;
    }
    return undefined;
  };
  // The module a namespace identifier stands for: a namespace import, or a named import whose
  // exported name is a namespace however many re-exports stand between them.
  const namespaceOf = (module, identifier) => {
    const direct = module.namespaces.get(identifier.text);
    if (direct) return direct;
    const imported = module.imports.get(identifier.text);
    return imported ? exportedNamespace(imported.target, imported.imported) : undefined;
  };
  const memberOf = (node) => ts.isPropertyAccessExpression(node) ? node.name.text
    : ts.isElementAccessExpression(node) && ts.isStringLiteralLike(node.argumentExpression)
      ? node.argumentExpression.text : null;
  // The module a namespace expression stands for, nested members included: `idx.p` is the
  // namespace `p` exported from the module behind `idx`, as readily as `idx` is that module.
  // Anything that isn't a namespace at some hop answers nothing, which keeps `deps.factories`
  // reading by its member name below.
  const namespaceExpression = (module, expression) => {
    const held = unwrap(expression);
    if (ts.isIdentifier(held)) return namespaceOf(module, held);
    const member = memberOf(held);
    if (member === null) return undefined;
    const parent = namespaceExpression(module, held.expression);
    return parent ? exportedNamespace(parent, member) : undefined;
  };
  const calleeName = (module, expression) => {
    const callee = unwrap(expression);
    if (ts.isIdentifier(callee)) {
      const imported = module.imports.get(callee.text);
      return imported ? originalName(imported.target, imported.imported) : callee.text;
    }
    const member = memberOf(callee);
    if (member === null) return null;
    // A namespace member resolves through the module behind the namespace (`#3469`), so
    // `p.make({})` is judged where `p.createPanel({})` always was. Anything else keeps its
    // member name, which is how the search owners arrive through `deps.factories`.
    const namespace = namespaceExpression(module, callee.expression);
    return namespace ? originalName(namespace, member) : member;
  };
  for (const module of modules.values()) {
    visit(module.source, (node) => {
      if (!ts.isCallExpression(node) && !ts.isNewExpression(node) && !ts.isTaggedTemplateExpression(node)) return;
      for (const factory of byName.get(calleeName(module, ts.isTaggedTemplateExpression(node) ? node.tag : node.expression)) ?? []) {
        if (!factory.ambiguous) factory.calls.push({ module, node, file: module.file, line: module.line(node) });
      }
    });
  }
  for (const factory of factories) {
    if (factory.name && !factory.ambiguous && factory.calls.length === 0) {
      problems.push(`${factory.file}:${factory.line}: ${factory.name} takes ${factory.type.name}, whose ${factory.type.optional.join(" and ")} is optional, but nothing under web/src calls ${factory.name}; a factory nothing constructs is dead, or constructed where this checker can't see`);
    }
  }

  // What an identifier means where it stands, lexically: the nearest parameter, local, function,
  // import or top-level declaration that binds it. Both accepted values need this. A root capture
  // is only the page's own where nothing nearer shadows it, and a forward is only a forward where
  // the object it reads from is really the enclosing factory's dependency parameter.
  const boundBy = (nameNode, name) => {
    if (ts.isIdentifier(nameNode)) return nameNode.text === name ? { element: null } : null;
    for (const element of nameNode.elements) {
      if (ts.isOmittedExpression(element)) continue;
      if (ts.isIdentifier(element.name) && element.name.text === name) return { element };
      const inner = ts.isIdentifier(element.name) ? null : boundBy(element.name, name);
      if (inner) return inner;
    }
    return null;
  };
  const variableBinding = (declarations, name) => {
    for (const declaration of declarations) {
      const bound = boundBy(declaration.name, name);
      if (bound) return { kind: "variable", node: declaration, ...bound };
    }
    return null;
  };
  const statementBinding = (statements, name) => {
    for (const statement of statements) {
      if ((ts.isFunctionDeclaration(statement) || ts.isClassDeclaration(statement) ||
          ts.isEnumDeclaration(statement) || ts.isModuleDeclaration(statement)) && statement.name?.text === name) {
        return { kind: ts.isFunctionDeclaration(statement) ? "function" : "other", node: statement };
      }
      if (ts.isVariableStatement(statement)) {
        const bound = variableBinding(statement.declarationList.declarations, name);
        if (bound) return bound;
      }
      if (ts.isImportDeclaration(statement) && statement.importClause) {
        const clause = statement.importClause;
        const bindings = clause.namedBindings;
        if (clause.name?.text === name || (bindings && ts.isNamespaceImport(bindings) && bindings.name.text === name) ||
            (bindings && !ts.isNamespaceImport(bindings) && bindings.elements.some((e) => e.name.text === name))) {
          return { kind: "import", node: statement };
        }
      }
    }
    return null;
  };
  // A `var` belongs to the whole function around it, however deep its block stands.
  const varBinding = (body, name) => {
    let found = null;
    const walk = (node) => {
      if (found || (node !== body && ts.isFunctionLike(node))) return;
      if (ts.isVariableDeclarationList(node) && !(node.flags & (ts.NodeFlags.Let | ts.NodeFlags.Const))) {
        found = variableBinding(node.declarations, name);
      }
      if (!found) ts.forEachChild(node, walk);
    };
    walk(body);
    return found;
  };
  const bindingOf = (identifier) => {
    const name = identifier.text;
    for (let node = identifier.parent; node; node = node.parent) {
      if (ts.isCatchClause(node) && node.variableDeclaration) {
        const bound = variableBinding([node.variableDeclaration], name);
        if (bound) return bound;
      } else if (ts.isFunctionLike(node)) {
        for (const parameter of node.parameters ?? []) {
          const bound = boundBy(parameter.name, name);
          if (bound) return { kind: "parameter", node: parameter, fn: node, ...bound };
        }
        if (ts.isFunctionExpression(node) && node.name?.text === name) return { kind: "function", node };
        const hoisted = node.body ? varBinding(node.body, name) : null;
        if (hoisted) return hoisted;
      } else if ((ts.isForStatement(node) || ts.isForInStatement(node) || ts.isForOfStatement(node)) &&
          node.initializer && ts.isVariableDeclarationList(node.initializer)) {
        const bound = variableBinding(node.initializer.declarations, name);
        if (bound) return bound;
      } else if (ts.isBlock(node) || ts.isSourceFile(node) || ts.isModuleBlock(node)) {
        const bound = statementBinding(node.statements, name) ?? (ts.isSourceFile(node) ? varBinding(node, name) : null);
        if (bound) return bound;
      } else if (ts.isCaseBlock(node)) {
        const bound = statementBinding(node.clauses.flatMap((clause) => [...clause.statements]), name);
        if (bound) return bound;
      } else if ((ts.isClassDeclaration(node) || ts.isClassExpression(node)) && node.name?.text === name) {
        return { kind: "other", node };
      }
    }
    return null;
  };

  // The page's own captures, named where they live: the entry's two captures and the
  // credential session it took from the server access, plus that same session inside
  // app/server.ts, which is where `createApi` is constructed. Spelling the name in another file
  // proves nothing, and neither does a parameter or a local that shadows it, so anything else
  // fails closed. If the composition root moves one of these, move its row here with it.
  const isPageCapture = (module, identifier) => {
    const binding = bindingOf(identifier);
    if (!binding) return false;
    if (module.file === "app/server.ts" && identifier.text === "credential") {
      return binding.kind === "function" && mentionsSession(binding.node.type);
    }
    if (module.file !== "app/main.js") return false;
    if (identifier.text === "captureCredential" || identifier.text === "captureCredentialAct") {
      return binding.kind === "function" && ts.isSourceFile(binding.node.parent);
    }
    if (identifier.text !== "credential" || binding.kind !== "variable" || !binding.element ||
        (binding.element.propertyName?.text ?? "credential") !== "credential") return false;
    const declaration = binding.node;
    const access = declaration.initializer && ts.isIdentifier(declaration.initializer) &&
      declaration.initializer.text === "serverAccess" ? bindingOf(declaration.initializer) : null;
    const made = access?.kind === "variable" && !access.element ? unwrap(access.node.initializer) : null;
    return ts.isSourceFile(declaration.parent.parent.parent) && made && ts.isCallExpression(made) &&
      ts.isIdentifier(made.expression) && made.expression.text === "createServerAccess";
  };

  // Where a forward's capture comes from. A parent whose own capture is required already counts,
  // since the type checker refuses a construction that leaves it out and this checker deliberately
  // leaves required captures there. An optional parent counts only through the graph below.
  const forwardOf = (module, identifier, property) => {
    const binding = bindingOf(identifier);
    if (binding?.kind !== "parameter" || binding.element || !ts.isIdentifier(binding.node.name)) {
      return { bad: `${identifier.text} is not the dependency parameter of the function around this construction` };
    }
    const type = typesOfParameter(module, binding.node).find((one) => one.members.has(property));
    if (!type) return { bad: `${identifier.text}'s type declares no ${property} to forward` };
    if (!type.members.get(property).optional) return { kind: "proven" };
    const factory = factories.find((one) => one.node === binding.fn && one.parameter === binding.node && one.type === type);
    return factory ? { kind: "forward", factory }
      : { bad: `the function around this construction is no factory this checker recognises for ${type.name}` };
  };

  // 4. What each construction hands in. The dependency argument must be an object literal, with an
  // `as` taken off where the search owners need one, and the capture must stand there written out.
  // A spread doesn't satisfy it, because a spread is where a missing dependency hides best, and
  // neither does a shorthand, a getter, a method, `undefined`, `null` or a function answering
  // true: the checker knows the shapes production uses and refuses the rest, rather than guessing
  // that an unfamiliar expression must be a capture somehow.
  const shown = (module, node) => `\`${node.getText(module.source).replace(/\s+/g, " ").slice(0, 80)}\``;
  const propertyName = (node) => {
    if (!node.name) return null;
    if (ts.isIdentifier(node.name) || ts.isStringLiteral(node.name) || ts.isNumericLiteral(node.name)) return node.name.text;
    if (ts.isComputedPropertyName(node.name) && ts.isStringLiteralLike(node.name.expression)) return node.name.expression.text;
    return null;
  };
  // Whether a spread standing after the capture could replace it. `createApi` spreads a conditional
  // literal holding another dependency, which plainly can't; a spread of an object this checker
  // can't see into might hold anything, so it counts as a replacement waiting to happen.
  const spreadMayCarry = (expression, property) => {
    const node = unwrap(expression);
    if (ts.isObjectLiteralExpression(node)) {
      return node.properties.some((one) => ts.isSpreadAssignment(one)
        ? spreadMayCarry(one.expression, property)
        : propertyName(one) === null || propertyName(one) === property);
    }
    if (ts.isConditionalExpression(node)) return spreadMayCarry(node.whenTrue, property) || spreadMayCarry(node.whenFalse, property);
    if (ts.isBinaryExpression(node)) {
      return node.operatorToken.kind === ts.SyntaxKind.AmpersandAmpersandToken
        ? spreadMayCarry(node.right, property)
        : spreadMayCarry(node.left, property) || spreadMayCarry(node.right, property);
    }
    return !(node.kind === ts.SyntaxKind.NullKeyword || node.kind === ts.SyntaxKind.TrueKeyword ||
      node.kind === ts.SyntaxKind.FalseKeyword || (ts.isIdentifier(node) && node.text === "undefined") ||
      ts.isArrayLiteralExpression(node) || ts.isStringLiteralLike(node));
  };
  const plainCall = (node) => node && ts.isCallExpression(node) && !node.questionDotToken && node.arguments.length === 0 ? node : null;
  const arrowCall = (node) => ts.isArrowFunction(node) && node.parameters.length === 0 ? plainCall(unwrap(node.body)) : null;
  const judgeValue = (module, property, expression) => {
    const value = unwrap(expression);
    const accepted = property === "credential"
      ? "`credential()` or `() => credential()`, the page's own session"
      : `\`() => ${property}()\` in the entry, \`deps.${property}\`, or \`() => deps.${property}()\``;
    const unknown = { bad: `is constructed with ${property}: ${shown(module, value)}, which is no capture this checker recognises; write ${accepted}, or teach web/architecture.mjs the shape` };
    if (property === "credential") {
      const call = plainCall(value) ?? arrowCall(value);
      return call && ts.isIdentifier(call.expression) && call.expression.text === "credential" &&
        isPageCapture(module, call.expression) ? { kind: "proven" } : unknown;
    }
    const arrow = arrowCall(value);
    if (arrow && ts.isIdentifier(arrow.expression) && arrow.expression.text === property) {
      return isPageCapture(module, arrow.expression) ? { kind: "proven" } : unknown;
    }
    const read = ts.isPropertyAccessExpression(value) ? value
      : arrow && ts.isPropertyAccessExpression(arrow.expression) ? arrow.expression : null;
    if (!read || read.questionDotToken || read.name.text !== property || !ts.isIdentifier(read.expression)) return unknown;
    const forward = forwardOf(module, read.expression, property);
    return forward.bad
      ? { bad: `is constructed forwarding ${read.expression.text}.${property}, but ${forward.bad}` }
      : forward;
  };
  const judgeCall = (factory, call, property) => {
    const fail = (why) => { problems.push(`${call.file}:${call.line}: ${factory.name} ${why}`); return { kind: "bad", call }; };
    const optional = `${property}, which ${factory.type.name} (${factory.type.file}:${factory.type.line}) makes optional`;
    const args = call.node.arguments ?? [];
    if (args.slice(0, factory.index + 1).some((one) => ts.isSpreadElement(one))) {
      return fail(`is constructed through a spread argument, so this checker can't tell what stands for ${factory.type.name}; pass the dependencies as an object literal`);
    }
    const argument = unwrap(args[factory.index]);
    if (!argument) return fail(`is constructed without argument ${factory.index + 1}, where ${factory.type.name} and its optional ${property} stand`);
    if (!ts.isObjectLiteralExpression(argument)) {
      return fail(`is constructed with ${shown(call.module, argument)} where ${factory.type.name} stands, not an object literal with ${optional}, written out`);
    }
    const written = argument.properties.map((one, at) => ({ one, at })).filter(({ one }) => !ts.isSpreadAssignment(one) && propertyName(one) === property);
    if (written.length === 0) {
      const spread = argument.properties.some((one) => ts.isSpreadAssignment(one));
      return fail(`is constructed without ${optional}, so it keeps whatever default the module stands in for the page's credential${spread ? "; a spread doesn't satisfy it" : ""}. Write the capture out at the construction`);
    }
    // The last spelling is the one the object keeps, and whatever stands behind it has to be
    // plainly unable to replace it, or the written capture is decoration.
    const { one: entry, at } = written[written.length - 1];
    for (const later of argument.properties.slice(at + 1)) {
      if (ts.isSpreadAssignment(later) && spreadMayCarry(later.expression, property)) {
        return fail(`is constructed with ${property} written out and a spread after it that may replace it (${shown(call.module, later)}); move the capture behind the spread`);
      }
      if (!ts.isSpreadAssignment(later) && propertyName(later) === null) {
        return fail(`is constructed with ${property} written out and a computed property after it that may replace it; move the capture behind it`);
      }
    }
    if (!ts.isPropertyAssignment(entry)) {
      const shape = ts.isShorthandPropertyAssignment(entry) ? "a shorthand"
        : ts.isGetAccessorDeclaration(entry) ? "a getter" : "a method";
      return fail(`is constructed with ${property} as ${shape}, which this checker doesn't read as a capture; write the capture out as a property`);
    }
    const judged = judgeValue(call.module, property, entry.initializer);
    return judged.bad ? fail(judged.bad) : { ...judged, call };
  };
  for (const factory of factories) {
    if (!factory.name || factory.ambiguous) continue;
    for (const property of factory.type.optional) {
      factory.judged.set(property, factory.calls.map((call) => judgeCall(factory, call, property)));
    }
  }

  // 5. The forwards, resolved as the small graph they are. A capture a factory forwards from its
  // own dependencies is only real where that factory's own capture is real at every construction,
  // so one unproved parent unproves what's behind it, and a ring of factories each forwarding from
  // the next reaches the page's capture nowhere at all.
  const state = new Map();
  const stack = [];
  const prove = (factory, property) => {
    const id = `${factory.id}:${property}`;
    if (state.has(id) && state.get(id) !== "open") return state.get(id);
    if (!factory.name || factory.ambiguous || factory.calls.length === 0) {
      state.set(id, false);
      return false;
    }
    state.set(id, "open");
    stack.push({ factory, property });
    let proven = true;
    for (const judged of factory.judged.get(property) ?? []) {
      if (judged.kind === "bad") proven = false;
      else if (judged.kind === "forward") {
        const parent = judged.factory;
        if (state.get(`${parent.id}:${property}`) === "open") {
          proven = false;
          const at = stack.findIndex((one) => one.factory === parent && one.property === property);
          const ring = [...stack.slice(at).map((one) => one.factory.name), parent.name].join(" -> ");
          problems.push(`${judged.call.file}:${judged.call.line}: ${factory.name} is constructed inside a cycle of forwards (${ring}), so none of those captures reaches the page's own`);
        } else if (!prove(parent, property)) {
          proven = false;
          problems.push(`${judged.call.file}:${judged.call.line}: ${factory.name} is constructed forwarding the ${property} of ${parent.name} (${parent.type.name} in ${parent.type.file}:${parent.type.line}), but that capture isn't proven real at every construction of ${parent.name}`);
        }
      }
    }
    stack.pop();
    state.set(id, proven);
    return proven;
  };
  for (const factory of factories) for (const property of factory.type.optional) prove(factory, property);
  return {
    problems: [...new Set(problems)],
    interfaces: interfaces.map(({ file, name, line, optional }) => ({ file, name, line, properties: [...optional] })),
    factories: factories.map((factory) => ({ name: factory.name, file: factory.file, line: factory.line,
      interface: factory.type.name, interfaceFile: factory.type.file, parameter: factory.index,
      properties: [...factory.type.optional] })),
    constructions: factories.flatMap((factory) => factory.calls.map((call) => (
      { factory: factory.name, file: call.file, line: call.line }))),
  };
}

/**
 * Every optional credential capture under `src` that production doesn't really reach, as sentences
 * naming the file and line; empty when there are none (`#3469 system-messages-page`).
 */
export function checkCaptureWiring(src = join(WEB, "src"), ts = loadTool("typescript")) {
  return captureWiringOf(src, ts).problems;
}

/**
 * What `checkCaptureWiring` found to judge under `src`: the dependency types making a capture
 * optional, their factories, and the constructions of those factories, beside the problems. A test
 * can hold the real tree to a floor here, since a checker that quietly stopped finding interfaces
 * would otherwise report a clean tree with nothing in it.
 */
export function captureWiringInventory(src = join(WEB, "src"), ts = loadTool("typescript")) {
  return captureWiringOf(src, ts);
}

/**
 * Every violation of the page's import directions under `src` (default web/src), beside every
 * optional credential capture production doesn't reach, as sentences naming the file and line;
 * empty when there are none. The wiring rides here rather than in a step of its own, so
 * `make typecheck`, which ends with this file, carries it.
 */
export function checkArchitecture(src = join(WEB, "src"), ts = loadTool("typescript")) {
  const problems = [];
  const files = modulesBelow(src);
  /** @type {Map<string, string[]>} */
  const graph = new Map();
  const parsed = new Map();
  for (const file of files) {
    const own = packageOf(file);
    if (own === null) {
      problems.push(`${file}: in no package of web/architecture.mjs PACKAGES; add its directory there, with what it may import`);
    }
    const next = [];
    graph.set(file, next);
    const text = readFileSync(join(src, file), "utf8");
    const source = parseModule(ts, file, text);
    parsed.set(file, source);
    if (!text.startsWith("// GENERATED by ")) {
      for (const { line, what } of sayingsOf(ts, file, text, (own !== null && PLATFORM_PACKAGES.has(own)) || PLATFORM_FILES.has(file), source)) {
        problems.push(`${file}:${line}: ${what}`);
      }
    }
    for (const { specifier, line, kind } of importsOf(ts, file, text, source)) {
      const where = `${file}:${line}`;
      if (kind !== "static") {
        problems.push(`${where}: a ${kind} import (${specifier}); the page's modules import statically, by relative path`);
        continue;
      }
      if (!specifier.startsWith("./") && !specifier.startsWith("../")) {
        problems.push(`${where}: imports "${specifier}", which is not a relative path; the page's modules use no packages`);
        continue;
      }
      const target = relative(src, resolve(dirname(join(src, file)), specifier)).split(sep).join("/");
      if (target.startsWith("..") || !existsSync(join(src, target)) || statSync(join(src, target)).isDirectory()) {
        problems.push(`${where}: imports "${specifier}", which is no module under web/src`);
        continue;
      }
      next.push(target);
      const theirs = packageOf(target);
      if (own === null || theirs === null || theirs === own) continue;
      const allowed = PACKAGES[own];
      if (allowed !== "*" && !allowed.includes(theirs)) {
        problems.push(`${where}: ${own} may not import ${theirs} ("${specifier}"); ${own} may import ${allowed.length ? allowed.join(", ") : "no other package"}`);
      }
      if (target !== `${theirs}/index.ts`) {
        problems.push(`${where}: imports ${target}, inside ${theirs}; another package is imported only through ${theirs}/index.ts`);
      }
    }
  }
  problems.push(...cycles(graph), ...captureWiringOf(src, ts, parsed).problems);
  return problems;
}

/** Every cycle between files in `graph`, once each, as a sentence. */
function cycles(graph) {
  const found = [];
  const state = new Map();
  const stack = [];
  const visit = (file) => {
    state.set(file, "open");
    stack.push(file);
    for (const next of graph.get(file) || []) {
      if (state.get(next) === "open") {
        found.push(`a cycle between files: ${[...stack.slice(stack.indexOf(next)), next].join(" -> ")}`);
      } else if (!state.has(next)) {
        visit(next);
      }
    }
    stack.pop();
    state.set(file, "done");
  };
  for (const file of graph.keys()) if (!state.has(file)) visit(file);
  return found;
}

if (process.argv[1] && resolve(process.argv[1]) === fileURLToPath(import.meta.url)) {
  const at = process.argv.indexOf("--src");
  const problems = checkArchitecture(at > 0 ? resolve(process.argv[at + 1]) : undefined);
  for (const problem of problems) console.error(problem);
  if (problems.length > 0) process.exit(1);
  console.log("web/src: every import goes the page's way, no module says what the page's modules do not, and no resolved construction leaves an optional capture unwired");
}
