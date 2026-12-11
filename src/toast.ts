// Toast notifications, plus the single most-recent "Undo" action a hotkey can trigger.

export interface ActionToastOptions {
  message: string;
  kind?: "info" | "error";
  undoLabel?: string;
  onUndo?: () => void | Promise<void>;
  durationMs?: number;
}

let toastHost: HTMLElement | null = null;
let activeUndo: { run: () => void; expiresAt: number } | null = null;

export function triggerLastUndo(): boolean {
  if (!activeUndo || performance.now() > activeUndo.expiresAt) {
    activeUndo = null;
    return false;
  }
  const fn = activeUndo.run;
  activeUndo = null;
  fn();
  return true;
}

export function toastAction(opts: ActionToastOptions): void {
  if (!toastHost) {
    toastHost = document.createElement("div");
    toastHost.className = "toasts";
    toastHost.setAttribute("role", "status");
    toastHost.setAttribute("aria-live", "polite");
    document.body.append(toastHost);
  }
  const kind = opts.kind ?? "info";
  const dwell = opts.durationMs ?? (opts.onUndo ? 5000 : 3600);
  const el = document.createElement("div");
  el.className = `toast toast-${kind}${opts.onUndo ? " toast-actionable" : ""}`;
  const msg = document.createElement("span");
  msg.textContent = opts.message;
  el.append(msg);

  let dismissed = false;
  const dismiss = () => {
    if (dismissed) return;
    dismissed = true;
    el.classList.add("out");
    setTimeout(() => el.remove(), 350);
  };

  if (opts.onUndo) {
    const btn = document.createElement("button");
    btn.type = "button";
    btn.className = "toast-undo";
    btn.textContent = opts.undoLabel ?? "Undo";
    const runUndo = () => {
      if (dismissed) return;
      dismiss();
      void Promise.resolve(opts.onUndo?.()).catch((e) => toast(String(e), "error"));
    };
    btn.addEventListener("click", runUndo);
    el.append(btn);
    activeUndo = { run: runUndo, expiresAt: performance.now() + dwell };
  }

  toastHost.append(el);
  setTimeout(dismiss, dwell);
}

export function toast(message: string, kind: "info" | "error" = "info"): void {
  toastAction({ message, kind });
}
