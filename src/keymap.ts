// Centralized, cross-platform, user-configurable keyboard shortcut registry.
//
// * Uses `Mod` to map cleanly to `Cmd` (metaKey) on macOS and `Ctrl` (ctrlKey) on Windows/Linux.
// * Respects `ui-craft` Pillar C: single-key shortcuts yield to editable inputs (`isEditableTarget`),
//   `Escape` remains reserved for the LIFO overlay stack, and Windows `F10` menu-theft is blocked
//   in capture phase whenever `F10` is bound.

export type ActionId =
  | "play_pause"
  | "prev_track"
  | "next_track"
  | "surprise_me"
  | "focus_search"
  | "focus_search_alt"
  | "open_settings"
  | "locate_playing"
  | "toggle_drawer"
  | "tab_library"
  | "tab_galaxy"
  | "tab_radio"
  | "tab_jar"
  | "tab_scout"
  | "undo"
  | "show_hotkeys";

export interface ShortcutAction {
  id: ActionId;
  label: string;
  group: "Playback" | "Navigation & Workbench";
  defaultChord: string;
  allowInInput?: boolean;
}

export const SHORTCUT_ACTIONS: ShortcutAction[] = [
  { id: "play_pause", label: "Play / Pause", group: "Playback", defaultChord: "Space" },
  { id: "prev_track", label: "Previous track", group: "Playback", defaultChord: "Mod+ArrowLeft" },
  { id: "next_track", label: "Next track", group: "Playback", defaultChord: "Mod+ArrowRight" },
  { id: "surprise_me", label: "Surprise Me", group: "Playback", defaultChord: "O" },
  { id: "focus_search", label: "Unified search", group: "Navigation & Workbench", defaultChord: "Mod+K", allowInInput: true },
  { id: "focus_search_alt", label: "Quick search", group: "Navigation & Workbench", defaultChord: "/" },
  { id: "tab_library", label: "Library tab", group: "Navigation & Workbench", defaultChord: "Mod+1", allowInInput: true },
  { id: "tab_galaxy", label: "3D Galaxy tab", group: "Navigation & Workbench", defaultChord: "Mod+2", allowInInput: true },
  { id: "tab_radio", label: "DJ Mode tab", group: "Navigation & Workbench", defaultChord: "Mod+3", allowInInput: true },
  { id: "tab_jar", label: "Sample Jar tab", group: "Navigation & Workbench", defaultChord: "Mod+4", allowInInput: true },
  { id: "tab_scout", label: "Release Scout tab", group: "Navigation & Workbench", defaultChord: "Mod+5", allowInInput: true },
  { id: "locate_playing", label: "Locate playing track", group: "Navigation & Workbench", defaultChord: "Mod+L", allowInInput: true },
  { id: "toggle_drawer", label: "Toggle Queue / Inspector drawer", group: "Navigation & Workbench", defaultChord: "Mod+]", allowInInput: true },
  { id: "open_settings", label: "Open Settings", group: "Navigation & Workbench", defaultChord: "Mod+,", allowInInput: true },
  { id: "undo", label: "Undo recent queue / dislike edit", group: "Navigation & Workbench", defaultChord: "Mod+Z" },
  { id: "show_hotkeys", label: "Keyboard shortcuts sheet", group: "Navigation & Workbench", defaultChord: "?" },
];

export type KeyBindings = Record<ActionId, string>;

const STORAGE_KEY = "music-deck:keymap:v1";

export const IS_MAC =
  typeof navigator !== "undefined" && /Mac|iPhone|iPad|iPod/i.test(navigator.platform || navigator.userAgent);

export function defaultBindings(): KeyBindings {
  const out = {} as KeyBindings;
  for (const a of SHORTCUT_ACTIONS) out[a.id] = a.defaultChord;
  return out;
}

function loadBindings(): KeyBindings {
  const base = defaultBindings();
  try {
    const raw = localStorage.getItem(STORAGE_KEY);
    if (!raw) return base;
    const parsed = JSON.parse(raw) as Partial<Record<ActionId, string>>;
    for (const a of SHORTCUT_ACTIONS) {
      if (typeof parsed[a.id] === "string") {
        base[a.id] = parsed[a.id] as string;
      }
    }
  } catch {
    /* ignore malformed storage */
  }
  return base;
}

function normalizeKeyName(key: string): string {
  if (key === " ") return "Space";
  if (key.length === 1) return key.toUpperCase();
  return key;
}

export function eventToChord(e: KeyboardEvent): string | null {
  const k = e.key;
  if (k === "Control" || k === "Shift" || k === "Alt" || k === "Meta" || k === "OS") {
    return null;
  }
  const parts: string[] = [];
  const mod = IS_MAC ? e.metaKey : e.ctrlKey;
  const altMod = IS_MAC ? e.ctrlKey : e.metaKey;
  if (mod) parts.push("Mod");
  if (altMod) parts.push(IS_MAC ? "Ctrl" : "Meta");
  if (e.altKey) parts.push("Alt");
  // Avoid adding Shift for shifted punctuation like `?` or `/` when no other modifier is held.
  const isPunctuation = k.length === 1 && !/[a-zA-Z0-9]/.test(k);
  if (e.shiftKey && !(isPunctuation && !mod && !e.altKey && !altMod)) {
    parts.push("Shift");
  }
  parts.push(normalizeKeyName(k));
  return parts.join("+");
}

export function formatChord(chord: string): string {
  if (!chord.trim()) return "Unbound";
  return chord
    .split("+")
    .map((p) => {
      switch (p) {
        case "Mod":
          return IS_MAC ? "⌘" : "Ctrl";
        case "Alt":
          return IS_MAC ? "⌥" : "Alt";
        case "Shift":
          return IS_MAC ? "⇧" : "Shift";
        case "ArrowLeft":
          return "←";
        case "ArrowRight":
          return "→";
        case "ArrowUp":
          return "↑";
        case "ArrowDown":
          return "↓";
        default:
          return p;
      }
    })
    .join(" ");
}

export function findConflicts(bindings: KeyBindings): Map<ActionId, ActionId[]> {
  const byChord = new Map<string, ActionId[]>();
  for (const a of SHORTCUT_ACTIONS) {
    const ch = (bindings[a.id] ?? "").trim().toLowerCase();
    if (!ch) continue;
    const list = byChord.get(ch) ?? [];
    list.push(a.id);
    byChord.set(ch, list);
  }
  const conflicts = new Map<ActionId, ActionId[]>();
  for (const ids of byChord.values()) {
    if (ids.length > 1) {
      for (const id of ids) {
        conflicts.set(
          id,
          ids.filter((x) => x !== id),
        );
      }
    }
  }
  return conflicts;
}

class KeymapManager extends EventTarget {
  private bindings: KeyBindings = loadBindings();
  /** Set true while the user is actively recording a new shortcut in Settings. */
  recording = false;

  getAll(): KeyBindings {
    return { ...this.bindings };
  }

  get(id: ActionId): string {
    return this.bindings[id] ?? "";
  }

  set(id: ActionId, chord: string) {
    this.bindings[id] = chord.trim();
    this.persist();
  }

  resetAll() {
    this.bindings = defaultBindings();
    this.persist();
  }

  private persist() {
    try {
      localStorage.setItem(STORAGE_KEY, JSON.stringify(this.bindings));
    } catch {
      /* ignore quota */
    }
    this.dispatchEvent(new Event("change"));
  }

  sub(cb: () => void): () => void {
    this.addEventListener("change", cb);
    return () => this.removeEventListener("change", cb);
  }

  match(e: KeyboardEvent, typing: boolean): ActionId | null {
    if (this.recording) return null;
    const chord = eventToChord(e);
    if (!chord) return null;
    const target = chord.toLowerCase();
    for (const a of SHORTCUT_ACTIONS) {
      const bound = (this.bindings[a.id] ?? "").trim().toLowerCase();
      if (!bound || bound !== target) continue;
      if (typing && !a.allowInInput) continue;
      return a.id;
    }
    return null;
  }
}

export const keymap = new KeymapManager();
