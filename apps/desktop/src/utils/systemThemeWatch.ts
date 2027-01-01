type ThemeWatch = {
  window: Pick<Window, "matchMedia" | "addEventListener" | "removeEventListener">;
  readNative: () => Promise<boolean>;
  listenNative: (listener: (dark: boolean) => void) => Promise<() => void>;
  setDark: (dark: boolean) => void;
};

// Native reads and listener registration may finish after a newer signal or unmount.
export function watchSystemTheme({ window: win, readNative, listenNative, setDark }: ThemeWatch) {
  const media = win.matchMedia?.("(prefers-color-scheme: dark)");
  let active = true;
  let revision = 0;
  let unlisten: (() => void) | undefined;

  function refresh(fallback: () => boolean | undefined) {
    if (!active) return;
    const requested = ++revision;
    void readNative().then(
      (dark) => { if (active && requested === revision) setDark(Boolean(dark)); },
      () => {
        if (!active || requested !== revision) return;
        const dark = fallback();
        if (dark !== undefined) setDark(dark);
      },
    );
  }

  const onFocus = () => refresh(() => media?.matches);
  const onMedia = (event: MediaQueryListEvent) => refresh(() => event.matches);
  onFocus();
  media?.addEventListener("change", onMedia);
  win.addEventListener("focus", onFocus);
  void listenNative((dark) => {
    if (!active) return;
    ++revision;
    setDark(Boolean(dark));
  }).then((stop) => {
    if (active) unlisten = stop;
    else stop();
  }).catch(() => {});

  return () => {
    if (!active) return;
    active = false;
    media?.removeEventListener("change", onMedia);
    win.removeEventListener("focus", onFocus);
    unlisten?.();
  };
}
