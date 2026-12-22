/**
 * `next`, but with every part that equals its counterpart in `previous` taken from
 * `previous`: a reply that changed one field gives a new object only for that field and
 * its parents, so selectors of anything else see what they saw before. Returns `previous`
 * itself when nothing differs. For plain JSON values.
 */
export function reconcile<T>(previous: T, next: T): T {
  if (Object.is(previous, next)) return previous;
  if (typeof previous !== "object" || typeof next !== "object" || previous === null || next === null) return next;
  if (Array.isArray(previous) !== Array.isArray(next)) return next;
  const before = previous as Record<string, unknown>;
  const after = next as Record<string, unknown>;
  const keys = Object.keys(after);
  let same = keys.length === Object.keys(before).length;
  const merged: Record<string, unknown> = Array.isArray(next) ? ([] as unknown as Record<string, unknown>) : {};
  for (const key of keys) {
    merged[key] = key in before ? reconcile(before[key], after[key]) : after[key];
    same &&= key in before && merged[key] === before[key];
  }
  return same ? previous : (merged as T);
}
