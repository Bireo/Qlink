/** A poll has a single owner. Retiring it invalidates in-flight completions too. */
export function serialPoll<T>(
  read: () => Promise<T>,
  accept: (value: T) => "again" | "stop",
  intervalMs: number,
): () => void {
  let active = true;
  let timeout: ReturnType<typeof setTimeout>;

  async function tick() {
    if (!active) return;
    let value: T;
    try {
      value = await read();
    } catch {
      if (active) timeout = setTimeout(tick, intervalMs);
      return;
    }
    if (!active) return;
    const outcome = accept(value);
    if (active && outcome === "again") timeout = setTimeout(tick, intervalMs);
  }

  timeout = setTimeout(tick, intervalMs);
  return () => {
    active = false;
    clearTimeout(timeout);
  };
}
