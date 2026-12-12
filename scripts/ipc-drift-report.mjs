#!/usr/bin/env node
// IPC drift report (docs/ipc-types-plan.md, step 3). On demand, not part of `npm run check`:
// it lists every difference between the ts-rs bindings (what Rust really sends/accepts) and the
// hand-written types in src/api.ts, so each can be classified before step 6 swaps them.
//
//   node scripts/ipc-drift-report.mjs            human-readable report
//   node scripts/ipc-drift-report.mjs --json     machine-readable
//
// Checks are assignability in both directions (not strict equality):
//   gen -> api fails: Rust can send a value the TS type does not admit (TS too narrow).
//   api -> gen fails: the TS type admits values Rust never sends (TS too wide / phantom field).
// For input types (UI -> Rust) the dangerous direction flips: api -> gen failing means the UI may
// send something Rust rejects.
import ts from "typescript";
import fs from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";

const root = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "..");
const asJson = process.argv.includes("--json");

// ---------------------------------------------------------------------------------------- inputs
const bindingsDir = path.join(root, "src", "bindings");
const genFiles = [];
(function walk(d) {
  for (const e of fs.readdirSync(d, { withFileTypes: true })) {
    const p = path.join(d, e.name);
    if (e.isDirectory()) walk(p);
    else if (e.name.endsWith(".ts")) genFiles.push(p);
  }
})(bindingsDir);
const genNames = new Map(genFiles.map((p) => [path.basename(p, ".ts"), p]));

// Types the UI sends (Deserialize-only, or used as a command argument).
const INPUT_TYPES = new Set([
  "RadioDeckAction", "PlaylistItemInput", "PlaylistMutationOp", "InspectTrackInput",
  "ApprovedMovePair", "TagApplyFile", "TagField",
]);
// Same shape, different name on each side.
const ALIASES = { FieldChange: "TagFieldChange", AudioPositionEvent: "PositionEvent" };

// Rust command -> return type, as a TS type expression over the generated names.
function rustToTs(t) {
  t = t.replace(/\s+/g, " ").trim();
  let m;
  if ((m = /^(?:R|Result)<(.*)>$/.exec(t))) return rustToTs(m[1].replace(/, ?String$/, ""));
  if ((m = /^Vec<(.*)>$/.exec(t))) return `Array<${rustToTs(m[1])}>`;
  if ((m = /^Option<(.*)>$/.exec(t))) return `(${rustToTs(m[1])}) | null`;
  if ((m = /^HashMap<String, ?(.*)>$/.exec(t))) return `{ [key in string]?: ${rustToTs(m[1])} }`;
  if ((m = /^\((.*)\)$/.exec(t))) return m[1].trim() === "" ? "null" : `[${m[1].split(",").map(rustToTs).join(", ")}]`;
  if (/^(String|&str|PathBuf)$/.test(t)) return "string";
  if (t === "bool") return "boolean";
  if (/^[ui](8|16|32|64|size)$|^f(32|64)$/.test(t)) return "number";
  if (/^(serde_json::)?Value$/.test(t)) return "G_JsonValue";
  if (/(^|::)Response$/.test(t)) return "ArrayBuffer";
  const name = t.split("::").pop();
  if (genNames.has(name)) return `G_${name}`;
  return `UNKNOWN /* ${t} */`;
}
const rustCmds = new Map();
(function walk(d) {
  for (const e of fs.readdirSync(d, { withFileTypes: true })) {
    const p = path.join(d, e.name);
    if (e.isDirectory()) walk(p);
    else if (e.name.endsWith(".rs")) {
      const s = fs.readFileSync(p, "utf8");
      const re = /#\[tauri::command[^\]]*\](?:\s*#\[[^\]]*\])*\s*pub (?:async )?fn (\w+)(?:<[^>]*>)?\s*\(([\s\S]*?)\)\s*(?:->\s*([^{]+))?\{/g;
      let m;
      while ((m = re.exec(s))) rustCmds.set(m[1], (m[3] || "()").trim());
    }
  }
})(path.join(root, "src-tauri", "src"));

// ------------------------------------------------------------------------------- virtual program
const virtualPath = path.join(root, "src", "__ipc_drift__.ts").replace(/\\/g, "/");
const lines = [];
for (const [n, p] of genNames) {
  const rel = "./" + path.relative(path.join(root, "src"), p).replace(/\\/g, "/").replace(/\.ts$/, "");
  lines.push(`import type { ${n} as G_${n} } from "${rel}";`);
}
const cmdAliases = [];
for (const [cmd, ret] of rustCmds) {
  cmdAliases.push(cmd);
  lines.push(`export type CMD_${cmd} = ${rustToTs(ret)};`);
}
for (const n of genNames.keys()) lines.push(`export type GEN_${n} = G_${n};`);
const virtualSrc = lines.join("\n") + "\n";

const configPath = path.join(root, "tsconfig.json");
const cfg = ts.parseJsonConfigFileContent(ts.readConfigFile(configPath, ts.sys.readFile).config, ts.sys, root);
const host = ts.createCompilerHost(cfg.options);
const norm = (f) => f.replace(/\\/g, "/").toLowerCase();
const origGet = host.getSourceFile.bind(host);
host.getSourceFile = (f, lang, ...rest) =>
  norm(f) === norm(virtualPath) ? ts.createSourceFile(f, virtualSrc, lang) : origGet(f, lang, ...rest);
const origExists = host.fileExists.bind(host);
host.fileExists = (f) => norm(f) === norm(virtualPath) || origExists(f);
const apiPath = path.join(root, "src", "api.ts");
const program = ts.createProgram([virtualPath, apiPath], cfg.options, host);
const checker = program.getTypeChecker();
const diags = ts.getPreEmitDiagnostics(program).filter((d) => d.file && norm(d.file.fileName) === norm(virtualPath));
if (diags.length) {
  for (const d of diags) console.error(ts.flattenDiagnosticMessageText(d.messageText, "\n"));
  process.exit(2);
}

const vf = program.getSourceFile(virtualPath);
const aliasType = new Map();
vf.forEachChild((n) => {
  if (ts.isTypeAliasDeclaration(n)) aliasType.set(n.name.text, checker.getTypeAtLocation(n.name));
});
const apiSf = program.getSourceFile(apiPath);
const apiTypes = new Map();
const apiSym = checker.getSymbolAtLocation(apiSf);
const apiReexports = new Set(); // api.ts names that are the generated type itself (step 6)
for (const s of checker.getExportsOfModule(apiSym)) {
  let t = s;
  if (t.flags & ts.SymbolFlags.Alias) {
    t = checker.getAliasedSymbol(t);
    if (t.declarations?.some((d) => norm(d.getSourceFile().fileName).includes("/src/bindings/"))) apiReexports.add(s.name);
  }
  const d = t.declarations?.[0];
  if (d && (ts.isInterfaceDeclaration(d) || ts.isTypeAliasDeclaration(d))) apiTypes.set(s.name, checker.getDeclaredTypeOfSymbol(t));
}
// backend.call("cmd", …) sites; since step 7 the return type comes from Commands[cmd]["ret"].
const apiCalls = [];
(function visit(n) {
  if (ts.isCallExpression(n) && ts.isPropertyAccessExpression(n.expression) &&
      n.expression.name.text === "call" && n.arguments[0] && ts.isStringLiteral(n.arguments[0])) {
    const type = checker.getAwaitedType(checker.getTypeAtLocation(n));
    apiCalls.push({ cmd: n.arguments[0].text, type,
      text: checker.typeToString(type), line: apiSf.getLineAndCharacterOfPosition(n.getStart()).line + 1 });
  }
  n.forEachChild(visit);
})(apiSf);

// ----------------------------------------------------------------------------------- comparison
const str = (t) => checker.typeToString(t, undefined, ts.TypeFormatFlags.NoTruncation | ts.TypeFormatFlags.InTypeAlias);
const assignable = (a, b) => checker.isTypeAssignableTo(a, b);
// `undefined` is how TS spells an optional field; optionality is reported separately, so only
// `null` counts as nullability here.
const isNull = (t) => !!(t.flags & ts.TypeFlags.Null);
const isUndef = (t) => !!(t.flags & (ts.TypeFlags.Undefined | ts.TypeFlags.Void));
const isJsonValue = (t) => t.aliasSymbol?.name === "JsonValue" ||
  (t.isUnion() && t.types.some(isNull) && ["string", "number", "boolean"].every((k) => t.types.some((x) => str(x) === k)));
// Discriminant of a tagged union: a property that is a string literal in every member.
function tagOf(members) {
  const first = members[0].getProperties().map((p) => p.name);
  return first.find((k) => members.every((m) => {
    const p = m.getProperty(k);
    return p && (checker.getTypeOfSymbol(p).flags & ts.TypeFlags.StringLiteral);
  }));
}
// A generated named type that is itself paired gets its own entry; don't repeat it under parents.
const namedPair = (g, a) => {
  const gn = g.aliasSymbol?.name ?? g.symbol?.name, an = a.aliasSymbol?.name ?? a.symbol?.name;
  return gn && an && genNames.has(gn) && (an === gn || ALIASES[gn] === an);
};
const stripNull = (t) => (t.isUnion() ? t.types.filter((x) => !isNull(x)) : isNull(t) ? [] : [t]);
const hasNull = (t) => (t.isUnion() ? t.types.some(isNull) : isNull(t));
function stripUndef(t) {
  if (!t.isUnion() || !t.types.some(isUndef)) return t;
  const rest = t.types.filter((x) => !isUndef(x));
  return rest.length === 1 ? rest[0] : checker.getUnionType ? checker.getUnionType(rest) : t;
}
const isPlainObject = (t) => !!(t.flags & (ts.TypeFlags.Object | ts.TypeFlags.Intersection)) && !checker.isArrayType(t) && t.getProperties().length > 0 && !t.getCallSignatures().length;

function compare(gen, api, at, out, depth = 0) {
  gen = stripUndef(gen); api = stripUndef(api);
  const g2a = assignable(gen, api), a2g = assignable(api, gen);
  if (g2a && a2g) return;
  if (isJsonValue(gen)) { out.push({ at, kind: "untyped-json", api: str(api) }); return; }
  if (depth > 0 && namedPair(gen, api)) { out.push({ at, kind: "see-own-entry", api: str(api) }); return; }
  // nullability
  if (hasNull(gen) !== hasNull(api)) {
    out.push({ at, kind: hasNull(gen) ? "rust-may-send-null" : "ts-allows-null", gen: str(gen), api: str(api) });
  }
  const gs = stripNull(gen), as = stripNull(api);
  if (depth < 5 && gs.length > 1 && as.length > 1 && gs.every(isPlainObject) && as.every(isPlainObject)) {
    const tag = tagOf(gs);
    if (tag && tagOf(as) === tag) {
      const key = (m) => checker.getTypeOfSymbol(m.getProperty(tag)).value;
      const gm = new Map(gs.map((m) => [key(m), m])), am = new Map(as.map((m) => [key(m), m]));
      for (const [k, g] of gm) {
        if (!am.has(k)) out.push({ at: `${at}<${k}>`, kind: "variant-missing-in-ts" });
        else compare(g, am.get(k), `${at}<${k}>`, out, depth + 1);
      }
      for (const k of am.keys()) if (!gm.has(k)) out.push({ at: `${at}<${k}>`, kind: "phantom-variant-in-ts" });
      return;
    }
  }
  if (depth < 5 && gs.length === 1 && as.length === 1) {
    const [g, a] = [gs[0], as[0]];
    if (depth > 0 && namedPair(g, a)) { out.push({ at, kind: "see-own-entry" }); return; }
    if (checker.isArrayType(g) && checker.isArrayType(a)) {
      return compare(checker.getTypeArguments(g)[0], checker.getTypeArguments(a)[0], at + "[]", out, depth + 1);
    }
    if (isPlainObject(g) && isPlainObject(a)) {
      const keys = new Set([...g.getProperties(), ...a.getProperties()].map((p) => p.name));
      for (const k of keys) {
        const gp = g.getProperty(k), ap = a.getProperty(k);
        const here = `${at}.${k}`;
        if (!ap) { out.push({ at: here, kind: "field-missing-in-ts", gen: str(checker.getTypeOfSymbol(gp)) }); continue; }
        if (!gp) { out.push({ at: here, kind: "phantom-field-in-ts", api: str(checker.getTypeOfSymbol(ap)) }); continue; }
        const go = !!(gp.flags & ts.SymbolFlags.Optional), ao = !!(ap.flags & ts.SymbolFlags.Optional);
        if (go !== ao) out.push({ at: here, kind: go ? "rust-may-omit" : "ts-marks-optional" });
        compare(checker.getTypeOfSymbol(gp), checker.getTypeOfSymbol(ap), here, out, depth + 1);
      }
      return;
    }
  }
  if (assignable(checker.getNonNullableType(gen), checker.getNonNullableType(api)) &&
      assignable(checker.getNonNullableType(api), checker.getNonNullableType(gen))) return; // only nullability
  out.push({ at, kind: !g2a && !a2g ? "incompatible" : !g2a ? "ts-too-narrow" : "ts-too-wide", gen: str(gen), api: str(api) });
}

const report = { types: [], commands: [], genOnly: [], apiOnly: [], skipped: [] };
const paired = new Set();
for (const n of genNames.keys()) {
  if (n === "JsonValue") continue;
  const apiName = apiTypes.has(n) ? n : ALIASES[n];
  if (!apiName || !apiTypes.has(apiName)) { report.genOnly.push(n); continue; }
  paired.add(apiName);
  const out = [];
  compare(aliasType.get(`GEN_${n}`), apiTypes.get(apiName), apiName === n ? n : `${n}~${apiName}`, out);
  report.types.push({ name: n, apiName, input: INPUT_TYPES.has(n), findings: out });
}
report.apiOnly = [...apiTypes.keys()].filter((n) => !paired.has(n)).sort();
for (const c of apiCalls) {
  if (!rustCmds.has(c.cmd)) { report.commands.push({ cmd: c.cmd, line: c.line, findings: [{ at: c.cmd, kind: "no-such-rust-command" }] }); continue; }
  const rt = aliasType.get(`CMD_${c.cmd}`);
  const rtext = rustCmds.get(c.cmd);
  if (/UNKNOWN/.test(str(rt))) { report.skipped.push({ cmd: c.cmd, rust: rtext }); continue; }
  if (c.text === "void" && /^(R<\(\)>|\(\))$/.test(rtext.replace(/\s/g, ""))) continue;
  const out = [];
  compare(rt, c.type, `${c.cmd}()`, out, 1); // depth 1: a paired named type is covered by its own entry
  if (out.length) report.commands.push({ cmd: c.cmd, line: c.line, rust: rtext, ts: c.text, findings: out });
}
const calledCmds = new Set(apiCalls.map((c) => c.cmd));
report.uncalled = [...rustCmds.keys()].filter((c) => !calledCmds.has(c)).sort();

if (asJson) { console.log(JSON.stringify(report, null, 2)); process.exit(0); }
const shown = (fs) => fs.filter((f) => f.kind !== "see-own-entry");
const fmt = (f) => `    ${f.kind.padEnd(20)} ${f.at}${f.gen ? `\n${" ".repeat(25)}rust: ${f.gen}` : ""}${f.api ? `\n${" ".repeat(25)}ts:   ${f.api}` : ""}`;
let total = 0;
console.log(`# IPC drift report — ${report.types.length} type pairs, ${apiCalls.length} api.ts call sites\n`);
for (const t of report.types.filter((t) => shown(t.findings).length)) {
  t.findings = shown(t.findings);
  total += t.findings.length;
  console.log(`${t.name}${t.apiName !== t.name ? ` (ts: ${t.apiName})` : ""}${t.input ? "  [input]" : ""}`);
  t.findings.forEach((f) => console.log(fmt(f)));
}
console.log(`\n## command return types (api.ts calls vs Rust)\n`);
for (const c of report.commands.filter((c) => shown(c.findings).length)) {
  c.findings = shown(c.findings);
  total += c.findings.length;
  console.log(`${c.cmd}  (api.ts:${c.line})  rust: ${c.rust ?? "-"}  ts: ${c.ts ?? "-"}`);
  c.findings.forEach((f) => console.log(fmt(f)));
}
console.log(`\n## unpaired\n  generated only: ${report.genOnly.join(", ") || "-"}\n  api.ts only: ${report.apiOnly.join(", ") || "-"}`);
console.log(`  commands not compared (untyped Rust return): ${report.skipped.map((s) => s.cmd).join(", ") || "-"}`);
console.log(`  Rust commands with no api.ts call site: ${report.uncalled.join(", ") || "-"}`);
console.log(`  api.ts types that are re-exported generated types: ${apiReexports.size}`);
console.log(`\n${total} findings`);
