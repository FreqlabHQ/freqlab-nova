/** A component's own class name, followed by the caller's when there is one. */
export function withClass(own: string, extra: string | undefined): string {
  return extra ? `${own} ${extra}` : own;
}
