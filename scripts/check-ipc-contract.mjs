#!/usr/bin/env node
// Checks the IPC contract that ts-rs can't: command names, argument names and types, return
// types, and event channels (docs/ipc-types-plan.md §5).
//
//   Rust side: every handler in `generate_handler!` (its signature, found by name under
//              src-tauri/src/) and every `Channel` constant in src-tauri/src/ipc_events.rs.
//   TS side:   `Commands` and `EventMap` in src/commands.ts, read with the TypeScript compiler.
//
// Both sides are reduced to one canonical type string and compared. Where the TS side is
// deliberately narrower than Rust, the difference must be listed in REFINEMENTS below.
//
//   node scripts/check-ipc-contract.mjs            check (exit 1 on any mismatch)
//   node scripts/check-ipc-contract.mjs --draft    print a Commands map derived from Rust

import { readFileSync, readdirSync, statSync } from "node:fs";
import { join, relative } from "node:path";
import ts from "typescript";

const ROOT = new URL("..", import.meta.url).pathname.replace(/^\/([A-Za-z]:)/, "$1");
const RUST = join(ROOT, "src-tauri", "src");
const COMMANDS_TS = join(ROOT, "src", "commands.ts");

/** Places where the TS type is deliberately narrower than the Rust one. Key: `cmd.arg`,
 *  `cmd.ret` or `event:channel`; value: the canonical TS type allowed there. */
const REFINEMENTS = {
  // Rust takes a mip level 0..=2 as u8.
  "load_cover_atlas.mip": "0|1|2|null",
  // Missing fields are filled by RadioParams' container-level #[serde(default)].
  "radio_start.params": "Partial<RadioParams>|null",
  // 0..5 star rating; `Stars` is `number`, named for readers.
  "rate_track.stars": "Stars|null",
  // Rust fills absent fields from AppConfig::default() (container #[serde(default)]).
  "save_app_config.config": "Partial<AppConfig>",
  // music-core responses passed through unchanged; checked by hand against music-core (§16).
  "search_loops.ret": "{count:number;loops:LoopSearchItem[];status:string}",
  "request_stems.body": "Record<string,unknown>",
  "request_stems.ret": "StemJobResponse",
  "get_stem_job.ret": "StemJobResponse",
  "core_sync.ret": "unknown",
  "core_health.ret": "CoreHealth",
  "core_enrich_delta.ret": "CoreEnrichTriggerResponse",
  "list_scenes.ret": "Record<string,unknown>[]",
  // Hotkeys and the OS media controls only ever send these three.
  "event:audio://media-key": '"next"|"previous"|"toggle"',
  "event:core://event": "unknown",
  "event:core://sync": "unknown",
};

const EXTRACTORS = /^(?:tauri::)?(?:State<.*>|AppHandle(?:<.*>)?|Window(?:<.*>)?|WebviewWindow(?:<.*>)?|ipc::Request<.*>|Request<.*>|ipc::Channel<.*>|Channel<.*>)$/;

// ------------------------------------------------------------------------------- helpers

function rustFiles(dir) {
  const out = [];
  for (const name of readdirSync(dir)) {
    const p = join(dir, name);
    if (statSync(p).isDirectory()) out.push(...rustFiles(p));
    else if (name.endsWith(".rs")) out.push(p);
  }
  return out;
}

/** Splits on `sep` at depth 0 of <>, (), [] and {}. */
function splitTop(s, sep = ",") {
  const parts = [];
  let depth = 0;
  let cur = "";
  for (let i = 0; i < s.length; i++) {
    const c = s[i];
    if ("<([{".includes(c)) depth++;
    else if (">)]}".includes(c) && s[i - 1] !== "-") depth--;
    if (c === sep && depth === 0) {
      parts.push(cur);
      cur = "";
    } else cur += c;
  }
  if (cur.trim()) parts.push(cur);
  return parts.map((p) => p.trim()).filter(Boolean);
}

/** `Outer<inner>` → ["Outer", "inner"], else null. */
function generic(t) {
  const m = /^([\w:]+)\s*<(.*)>$/s.exec(t);
  return m ? [m[1].split("::").pop(), m[2].trim()] : null;
}

const NUMBERS = new Set(["u8", "u16", "u32", "u64", "u128", "usize", "i8", "i16", "i32", "i64", "i128", "isize", "f32", "f64"]);

/** Rust type → canonical TS type string (the same form `canonTs` produces). */
function rustToTs(raw) {
  let t = raw.trim().replace(/\s+/g, " ");
  t = t.replace(/^&(?:'\w+ )?(?:mut )?/, "");
  if (t === "()") return "void";
  if (/^\[(.*)\]$/.test(t)) return arr(rustToTs(t.slice(1, -1)));
  const g = generic(t);
  if (g) {
    const [outer, inner] = g;
    const args = splitTop(inner);
    switch (outer) {
      case "R":
        return rustToTs(args[0]);
      case "Result":
        if (args[1]?.replace(/\s/g, "") !== "String") throw new Error(`Result with a non-String error: ${raw}`);
        return rustToTs(args[0]);
      case "Option":
        return union(rustToTs(args[0]), "null");
      case "Vec":
      case "VecDeque":
      case "HashSet":
      case "BTreeSet":
        return arr(rustToTs(args[0]));
      case "HashMap":
      case "BTreeMap":
        return `Record<${rustToTs(args[0])},${rustToTs(args[1])}>`;
      case "Box":
      case "Arc":
      case "Cow":
        return rustToTs(args[args.length - 1]);
      default:
        throw new Error(`unknown generic type: ${raw}`);
    }
  }
  if (/^\(.*\)$/s.test(t)) return `[${splitTop(t.slice(1, -1)).map(rustToTs).join(",")}]`;
  const name = t.split("::").pop();
  if (NUMBERS.has(name)) return "number";
  if (["String", "str", "PathBuf", "Path", "char"].includes(name)) return "string";
  if (name === "bool") return "boolean";
  if (name === "Value") return "JsonValue";
  if (name === "Response") return "ArrayBuffer";
  if (!/^[A-Z]\w*$/.test(name)) throw new Error(`unknown Rust type: ${raw}`);
  return name;
}

const arr = (t) => (/[|&]/.test(t) ? `(${t})[]` : `${t}[]`);
const union = (...ts) => [...new Set(ts.flatMap((t) => splitTop(t, "|")))].sort().join("|");

// ---------------------------------------------------------------------------- Rust side

function readRust() {
  const files = rustFiles(RUST).map((p) => ({ p, s: readFileSync(p, "utf8").replace(/\r\n/g, "\n") }));
  const main = files.find((f) => f.p.endsWith(join("src", "main.rs"))).s;
  const list = /generate_handler!\s*\[([\s\S]*?)\]/.exec(main);
  if (!list) throw new Error("generate_handler! not found in main.rs");
  const handlers = splitTop(list[1]).map((h) => h.split("::").pop());

  const problems = [];
  const commands = new Map();
  for (const name of handlers) {
    const hits = [];
    for (const { p, s } of files) {
      const re = new RegExp(`#\\[tauri::command(\\([^)]*\\))?\\]\\s*((?:#\\[[^\\]]*\\]\\s*)*)pub\\s+(?:async\\s+)?fn\\s+${name}\\s*(?:<[^>]*>)?\\s*\\(`, "g");
      for (const m of s.matchAll(re)) hits.push({ p, s, m });
    }
    if (hits.length !== 1) {
      problems.push(`command ${name}: found ${hits.length} #[tauri::command] fns with that name (want 1)`);
      continue;
    }
    const { p, s, m } = hits[0];
    if (m[1]) {
      problems.push(`command ${name}: #[tauri::command${m[1]}] changes argument casing; not supported`);
      continue;
    }
    // Parameters: up to the matching `)`.
    let i = m.index + m[0].length;
    let depth = 1;
    const start = i;
    while (depth) {
      const c = s[i++];
      if (c === "(") depth++;
      else if (c === ")") depth--;
    }
    const params = splitTop(s.slice(start, i - 1));
    const rest = s.slice(i, s.indexOf("{", i)).trim();
    const ret = rest.startsWith("->") ? rest.slice(2).replace(/\bwhere\b[\s\S]*$/, "").trim() : "()";
    const args = new Map();
    for (const param of params) {
      const colon = param.indexOf(":");
      const pname = param.slice(0, colon).replace(/^mut\s+/, "").trim();
      const ptype = param.slice(colon + 1).trim().replace(/\s+/g, " ");
      if (EXTRACTORS.test(ptype.replace(/^tauri::/, ""))) continue;
      const optional = generic(ptype)?.[0] === "Option";
      args.set(camel(pname), { ts: rustToTs(ptype), optional, rust: ptype });
    }
    commands.set(name, { args, ret: rustToTs(ret), rustRet: ret, file: relative(ROOT, p) });
  }

  const ev = files.find((f) => f.p.endsWith("ipc_events.rs"));
  const events = new Map();
  for (const m of ev.s.matchAll(/pub const (\w+): Channel<(.+?)> = Channel::new\("([^"]+)"\);/g)) {
    if (events.has(m[3])) problems.push(`event ${m[3]}: declared twice in ipc_events.rs`);
    events.set(m[3], { ts: rustToTs(m[2]), konst: m[1] });
  }
  // Events go out only through EmitEvent::emit_event; a raw emit bypasses the payload type.
  for (const { p, s } of files) {
    if (p === ev.p) continue;
    const code = s.split(/#\[cfg\(test\)\]\s*\nmod /)[0];
    for (const m of code.matchAll(/\.emit(?:_to|_filter|_str|_str_to)?\s*\(/g)) {
      const line = code.slice(0, m.index).split("\n").length;
      problems.push(`${relative(ROOT, p)}:${line}: raw .emit( — use app.emit_event(ipc_events::CHANNEL, &payload)`);
    }
  }
  return { commands, events, problems };
}

const camel = (s) => s.replace(/_([a-z0-9])/g, (_, c) => c.toUpperCase());

// ------------------------------------------------------------------------------ TS side

/** TS type node → canonical string: no whitespace, `Array<T>` → `T[]`, sorted unions,
 *  object literal members sorted. */
function canonTs(node, sf) {
  const k = ts.SyntaxKind;
  switch (node.kind) {
    case k.UnionType:
      return union(...node.types.map((t) => canonTs(t, sf)));
    case k.ArrayType:
      return arr(canonTs(node.elementType, sf));
    case k.ParenthesizedType:
      return canonTs(node.type, sf);
    case k.TypeReference: {
      const name = node.typeName.getText(sf);
      const args = node.typeArguments?.map((t) => canonTs(t, sf)) ?? [];
      if (name === "Array" && args.length === 1) return arr(args[0]);
      return args.length ? `${name}<${args.join(",")}>` : name;
    }
    case k.TypeLiteral:
      return `{${node.members
        .map((m) => `${m.name.getText(sf)}${m.questionToken ? "?" : ""}:${canonTs(m.type, sf)}`)
        .sort()
        .join(";")}}`;
    case k.TupleType:
      return `[${node.elements.map((t) => canonTs(t, sf)).join(",")}]`;
    case k.LiteralType:
      return node.literal.kind === k.NullKeyword ? "null" : node.getText(sf).replace(/'/g, '"');
    default:
      return node.getText(sf).replace(/\s+/g, "");
  }
}

function readTs() {
  const sf = ts.createSourceFile(COMMANDS_TS, readFileSync(COMMANDS_TS, "utf8"), ts.ScriptTarget.Latest, true);
  const find = (name) => sf.statements.find((s) => ts.isInterfaceDeclaration(s) && s.name.text === name);
  const commands = new Map();
  for (const m of find("Commands")?.members ?? []) {
    const name = m.name.getText(sf).replace(/^"|"$/g, "");
    const entry = { args: new Map(), ret: null, line: sf.getLineAndCharacterOfPosition(m.getStart(sf)).line + 1 };
    for (const part of m.type.members ?? []) {
      const key = part.name.getText(sf);
      if (key === "ret") entry.ret = canonTs(part.type, sf);
      else if (key === "args") {
        if (!ts.isTypeLiteralNode(part.type)) throw new Error(`Commands.${name}.args must be an object literal type`);
        for (const a of part.type.members)
          entry.args.set(a.name.getText(sf), { ts: canonTs(a.type, sf), optional: !!a.questionToken });
      }
    }
    commands.set(name, entry);
  }
  const events = new Map();
  for (const m of find("EventMap")?.members ?? []) events.set(m.name.getText(sf).replace(/^"|"$/g, ""), canonTs(m.type, sf));
  return { commands, events };
}

// -------------------------------------------------------------------------------- compare

const rust = readRust();

if (process.argv.includes("--draft")) {
  const show = (t) => t.replace(/\|/g, " | ").replace(/;/g, "; ").replace(/,/g, ", ");
  console.log("export interface Commands {");
  for (const [name, c] of rust.commands) {
    const args = [...c.args].map(([k, a]) => `${k}${a.optional ? "?" : ""}: ${show(a.ts)}`).join("; ");
    console.log(`  ${name}: { args: {${args ? ` ${args} ` : ""}}; ret: ${show(c.ret)} };`);
  }
  console.log("}\n\nexport interface EventMap {");
  for (const [ch, e] of rust.events) console.log(`  "${ch}": ${show(e.ts)};`);
  console.log("}");
  process.exit(0);
}

const tsSide = readTs();
const problems = [...rust.problems];
const used = new Set();
const allowed = (key, rustTs, tsTs) => {
  if (rustTs === tsTs) return true;
  if (REFINEMENTS[key] === tsTs) return used.add(key);
  return false;
};

for (const [name, r] of rust.commands) {
  const t = tsSide.commands.get(name);
  if (!t) {
    problems.push(`command ${name} (${r.file}) is missing from Commands in src/commands.ts`);
    continue;
  }
  const at = `src/commands.ts:${t.line} ${name}`;
  for (const [arg, ra] of r.args) {
    const ta = t.args.get(arg);
    if (!ta) {
      problems.push(`${at}: argument ${arg} (Rust ${ra.rust}) is missing`);
      continue;
    }
    // Tauri passes a missing key as None, so `k?: T | null` is fine for Option<T> only.
    const tsType = ta.optional ? union(ta.ts, "null") : ta.ts;
    if (ta.optional && !ra.optional) problems.push(`${at}: argument ${arg} is optional in TS but Rust requires it (${ra.rust})`);
    else if (!allowed(`${name}.${arg}`, ra.ts, tsType))
      problems.push(`${at}: argument ${arg} is ${tsType} in TS, Rust ${ra.rust} → ${ra.ts}`);
  }
  for (const arg of t.args.keys()) if (!r.args.has(arg)) problems.push(`${at}: argument ${arg} does not exist in Rust (${r.file})`);
  if (!allowed(`${name}.ret`, r.ret, t.ret)) problems.push(`${at}: returns ${t.ret} in TS, Rust ${r.rustRet} → ${r.ret}`);
}
for (const name of tsSide.commands.keys())
  if (!rust.commands.has(name)) problems.push(`Commands.${name} is not a registered command (generate_handler! in main.rs)`);

for (const [ch, e] of rust.events) {
  const t = tsSide.events.get(ch);
  if (t === undefined) problems.push(`event ${ch} (ipc_events::${e.konst}) is missing from EventMap`);
  else if (!allowed(`event:${ch}`, e.ts, t)) problems.push(`EventMap["${ch}"] is ${t}, Rust sends ${e.ts}`);
}
for (const ch of tsSide.events.keys()) if (!rust.events.has(ch)) problems.push(`EventMap["${ch}"] has no Channel in ipc_events.rs`);

for (const key of Object.keys(REFINEMENTS))
  if (!used.has(key)) problems.push(`REFINEMENTS["${key}"] is unused or no longer matches the TS type; update or remove it`);

if (problems.length) {
  console.error(`IPC contract: ${problems.length} problem(s)\n` + problems.map((p) => `  - ${p}`).join("\n"));
  process.exit(1);
}
console.log(`IPC contract OK: ${rust.commands.size} commands, ${rust.events.size} events, ${used.size} refinements.`);
