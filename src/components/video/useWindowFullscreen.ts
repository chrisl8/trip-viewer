import { useCallback, useEffect, useState } from "react";
import { getCurrentWindow } from "@tauri-apps/api/window";

/**
 * Fullscreen for Linux: makes the app window fullscreen, and the caller
 * stretches the video panel over it.
 *
 * Don't use the web `requestFullscreen()` there. The WebKitGTK bundled in
 * the AppImage aborts the whole app when a page enters fullscreen, and newer
 * versions show a fullscreen <video> as a black screen.
 */
export function useWindowFullscreen() {
  const [active, setActive] = useState(false);

  useEffect(() => {
    if (!active) return;
    const win = getCurrentWindow();
    const onError = (e: unknown) =>
      console.error("could not change window fullscreen", e);
    win.setFullscreen(true).catch(onError);

    const onKey = (e: KeyboardEvent) => {
      if (e.key === "Escape") setActive(false);
    };
    window.addEventListener("keydown", onKey);
    return () => {
      window.removeEventListener("keydown", onKey);
      win.setFullscreen(false).catch(onError);
    };
  }, [active]);

  const toggle = useCallback(() => setActive((on) => !on), []);
  return { active, toggle };
}
