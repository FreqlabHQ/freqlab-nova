// The editor's undo history. A gesture's start value is remembered at begin and the edit
// recorded at end if the value moved; data patches remember what they replaced. Replaying
// a step doesn't record a new one.
import type { EditHistory, UndoableAction } from "./types";

type Edit =
  | { kind: "param"; key: string; from: number; to: number }
  | { kind: "data"; before: Record<string, unknown>; after: Record<string, unknown> }
  | { kind: "action"; action: UndoableAction };

/** One undo step: a single edit, or every edit of a transaction. */
type Step = { name?: string; edits: Edit[] };

const MAX_STEPS = 200;

/** How replaying a step reaches the client: the same calls an editor makes. */
export type HistoryReplay = {
  /** Sets a parameter as one gesture. */
  param(key: string, value: number): void;
  data(patch: Record<string, unknown>): void;
};

export type HistoryRecorder = {
  readonly history: EditHistory;
  /** Records a parameter edit (nothing when the value didn't move). */
  param(key: string, from: number, to: number): void;
  data(before: Record<string, unknown>, after: Record<string, unknown>): void;
};

export function createHistory(replay: HistoryReplay): HistoryRecorder {
  const undoStack: Step[] = [];
  const redoStack: Step[] = [];
  const listeners = new Set<() => void>();
  let replaying = false;
  // The open transaction, if any; it joins the undo stack with its first edit.
  let transaction: Step | undefined;

  const changed = () => {
    for (const listener of listeners) listener();
  };
  const push = (step: Step) => {
    undoStack.push(step);
    if (undoStack.length > MAX_STEPS) undoStack.shift();
  };
  const record = (edit: Edit) => {
    if (replaying) return;
    if (!transaction) {
      push({ edits: [edit] });
    } else {
      if (transaction.edits.length === 0) push(transaction);
      transaction.edits.push(edit);
    }
    redoStack.length = 0;
    changed();
  };

  const apply = (step: Step, forward: boolean) => {
    replaying = true;
    try {
      const edits = forward ? step.edits : [...step.edits].reverse();
      for (const edit of edits) {
        switch (edit.kind) {
          case "param":
            replay.param(edit.key, forward ? edit.to : edit.from);
            break;
          case "data":
            replay.data(forward ? edit.after : edit.before);
            break;
          case "action":
            if (forward) edit.action.redo();
            else edit.action.undo();
            break;
        }
      }
    } finally {
      replaying = false;
    }
  };
  const move = (from: Step[], to: Step[], forward: boolean) => {
    transaction = undefined;
    const step = from.pop();
    if (!step) return false;
    apply(step, forward);
    to.push(step);
    changed();
    return true;
  };
  const stepName = (step: Step | undefined) => {
    if (step?.name !== undefined) return step.name;
    const only = step?.edits.length === 1 ? step.edits[0] : undefined;
    return only?.kind === "action" ? only.action.name : undefined;
  };

  const history: EditHistory = {
    undo: () => move(undoStack, redoStack, false),
    redo: () => move(redoStack, undoStack, true),
    canUndo: () => undoStack.length > 0,
    canRedo: () => redoStack.length > 0,
    clear() {
      transaction = undefined;
      undoStack.length = 0;
      redoStack.length = 0;
      changed();
    },
    subscribe(listener) {
      listeners.add(listener);
      return () => listeners.delete(listener);
    },
    beginTransaction(name) {
      transaction = { name, edits: [] };
    },
    endTransaction() {
      transaction = undefined;
    },
    perform(action) {
      action.redo();
      record({ kind: "action", action });
    },
    undoName: () => stepName(undoStack[undoStack.length - 1]),
    redoName: () => stepName(redoStack[redoStack.length - 1]),
  };

  return {
    history,
    param(key, from, to) {
      if (from !== to) record({ kind: "param", key, from, to });
    },
    data(before, after) {
      record({ kind: "data", before, after });
    },
  };
}
