import { invoke } from "@tauri-apps/api/core";
import type { DropExecutionResult, DropPreview, LocalizedMessage } from "./index";

export type Folder = {id: string; path: string; mode: "auto" | "review" | "paused"; profile_id: string; recursive: boolean};
export type Watches = {folders: Folder[]; profiles: [string,string][]; paused: boolean};
export type Review = {id: number; run_id: number; profile_id: string; path: string; time: number; reason: LocalizedMessage; inspectable: boolean};
export type Decision = {decision: "approved" | "rejected" | null; run_id: number | null; uncertain: boolean};
export type UndoState =
  | "available"
  | "recovery_required"
  | "undo_entry"
  | "not_applied"
  | "already_undone"
  | "trash_recovery"
  | "not_supported";
export type Row = {id: number; run_id: number; profile_id: string; rule: string; source: string; target: string | null; time: number; action: string; phase: string; status: string; committed: boolean; message: LocalizedMessage; uncertain: boolean; claimed: boolean; undo_state?: UndoState};
export type UndoOutcome = {results: {execution_record_id: number; status: string; message: LocalizedMessage}[]; uncertain: boolean; cleanup_failures: number};
export function newFolder(profile: string): Folder {
  return {id: crypto.randomUUID(), path: "", profile_id: profile, mode: "review", recursive: false};
}
export function historyFilter(filename: string, rule: string, start: string, end: string, run: number | null, offset: number) {
  const from = start ? new Date(start).getTime() : null;
  const to = end ? new Date(end).getTime() : null;
  if (Number.isNaN(from) || Number.isNaN(to) || (from !== null && to !== null && to <= from)) throw {key: "journal.interval"};
  return {filename: filename || null, rule: rule || null, from, to, run, offset};
}
export function undoHint(row: Pick<Row,"action"|"phase"|"status"|"committed"|"uncertain"|"claimed">) {
  if (row.uncertain) return "undo.recovery_required";
  if (row.phase !== "execution" || row.status !== "succeeded" || !row.committed) return "";
  if (row.claimed) return "undo.already_requested";
  if (row.action === "action.delete_trash") return "journal.trash";
  return ["action.copy","action.move","action.rename"].includes(row.action) ? null : "undo.not_supported";
}
type Approval = {id: number; token: string; highRisk: boolean};
export const operations = {
  watches: () => invoke<Watches>("get_watches"),
  save: (expected: Folder[], folders: Folder[]) => invoke<Watches>("save_watches", {expected, folders}),
  read: (folder: Folder) => invoke<string|null>("read_ignore", {folder}),
  write: (folder: Folder, before: string|null, text: string) => invoke<Watches>("save_ignore", {folder, before, text}),
  queue: (offset: number) => invoke<Review[]>("get_reviews", {offset}),
  inspect: (id: number) => invoke<DropPreview>("inspect_review", {id}),
  approve: (args: Approval) => invoke<DropExecutionResult>("approve_review", args),
  reject: (id: number) => invoke<void>("reject_review", {id}),
  lookup: (id: number) => invoke<Decision>("review_result", {id}),
  history: (filter: ReturnType<typeof historyFilter>) => invoke<Row[]>("get_history", {filter}),
  undo: (run: number, id: number|null) => invoke<UndoOutcome>("undo_history", {run, id}),
};
export class ReviewSession {
  id?: number;
  token = "";
  high = false;
  chosen = false;
  risk = false;
  open(id: number, token: string, high: boolean) {
    this.id = id;
    this.token = token;
    this.high = high;
    this.risk = false;
    this.chosen = !high;
  }
  choose(value: boolean) {
    this.chosen = value;
    if (!value) this.risk = false;
  }
  ready() { return !!this.token && this.chosen && (!this.high || this.risk); }
  async approve(send = operations.approve) {
    if (!this.ready() || this.id === undefined) return;
    const id = this.id;
    const token = this.token;
    this.token = "";
    return send({id, token, highRisk: this.high && this.risk});
  }
}

// Persist before sending a mutation. Each lookup is independent of the active preview.
export class ReviewLookups {
  private readonly key = "hajimi.review.lookups.v1";
  private readonly storage: Pick<Storage, "getItem" | "setItem" | "removeItem">;
  constructor(storage: Pick<Storage, "getItem" | "setItem" | "removeItem">) {
    this.storage = storage;
  }
  ids(): number[] {
    const ids: unknown = JSON.parse(this.storage.getItem(this.key) ?? "[]");
    if (!Array.isArray(ids) || !ids.every(id => Number.isSafeInteger(id) && id > 0)) throw Error(this.key);
    return ids;
  }
  has(id: number) { return this.ids().includes(id); }
  begin(id: number) {
    if (this.has(id)) throw { key: "queue.unknown", params: { id } };
    this.storage.setItem(this.key, JSON.stringify([...this.ids(),id]));
  }
  finish(id: number) {
    const rest = this.ids().filter(value => value !== id);
    if (rest.length) this.storage.setItem(this.key, JSON.stringify(rest));
    else this.storage.removeItem(this.key);
  }
  async check(id: number, lookup = operations.lookup) {
    const result = await lookup(id);
    if (result.uncertain === false) this.finish(id);
    return result;
  }
}
