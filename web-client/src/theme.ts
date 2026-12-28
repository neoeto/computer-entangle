export type WebThemeMode = "dark" | "light" | "system";
export type ResolvedWebTheme = "dark" | "light";

export const STORAGE_THEME = "entangle_web_theme";

export function isWebThemeMode(value: unknown): value is WebThemeMode {
  return value === "dark" || value === "light" || value === "system";
}

export function resolveWebTheme(
  mode: WebThemeMode,
  prefersLight: boolean,
): ResolvedWebTheme {
  if (mode === "light") return "light";
  if (mode === "dark") return "dark";
  return prefersLight ? "light" : "dark";
}

export function cycleWebThemeMode(mode: WebThemeMode): WebThemeMode {
  if (mode === "dark") return "light";
  if (mode === "light") return "system";
  return "dark";
}

export function themeModeLabel(mode: WebThemeMode): string {
  switch (mode) {
    case "dark":
      return "深色";
    case "light":
      return "浅色";
    case "system":
      return "跟随系统";
  }
}

export function themeModeIconSvg(mode: WebThemeMode): string {
  if (mode === "light") {
    return `<svg width="14" height="14" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><circle cx="12" cy="12" r="4"/><path d="M12 2v2"/><path d="M12 20v2"/><path d="m4.93 4.93 1.41 1.41"/><path d="m17.66 17.66 1.41 1.41"/><path d="M2 12h2"/><path d="M20 12h2"/><path d="m6.34 17.66-1.41 1.41"/><path d="m19.07 4.93-1.41 1.41"/></svg>`;
  }
  if (mode === "system") {
    return `<svg width="14" height="14" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.9" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><path d="M12 8a2.83 2.83 0 0 0 4 4 4 4 0 1 1-4-4"/><path d="M12 2v2"/><path d="M12 20v2"/><path d="m4.9 4.9 1.4 1.4"/><path d="m17.7 17.7 1.4 1.4"/><path d="M2 12h2"/><path d="M20 12h2"/><path d="m6.3 17.7-1.4 1.4"/><path d="m19.1 4.9-1.4 1.4"/></svg>`;
  }
  return `<svg width="14" height="14" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><path d="M12 3a6 6 0 0 0 9 9 9 9 0 1 1-9-9Z"/></svg>`;
}

export function loadWebThemeMode(): WebThemeMode {
  try {
    const raw = localStorage.getItem(STORAGE_THEME);
    return isWebThemeMode(raw) ? raw : "dark";
  } catch {
    return "dark";
  }
}

export function saveWebThemeMode(mode: WebThemeMode): void {
  try {
    localStorage.setItem(STORAGE_THEME, mode);
  } catch {
    // Ignore storage quota / private mode restrictions
  }
}

export function detectSystemPrefersLight(): boolean {
  return (
    typeof window !== "undefined" &&
    typeof window.matchMedia === "function" &&
    window.matchMedia("(prefers-color-scheme: light)").matches
  );
}

export function applyWebTheme(mode: WebThemeMode): ResolvedWebTheme {
  const resolved = resolveWebTheme(mode, detectSystemPrefersLight());
  if (typeof document !== "undefined") {
    document.documentElement.dataset.theme = resolved;
    document.documentElement.style.colorScheme = resolved;
  }
  return resolved;
}

export function subscribeSystemTheme(onChange: () => void): () => void {
  if (typeof window === "undefined" || typeof window.matchMedia !== "function") {
    return () => {};
  }
  const mql = window.matchMedia("(prefers-color-scheme: light)");
  const handler = () => onChange();
  if (typeof mql.addEventListener === "function") {
    mql.addEventListener("change", handler);
    return () => mql.removeEventListener("change", handler);
  }
  mql.addListener(handler);
  return () => mql.removeListener(handler);
}
