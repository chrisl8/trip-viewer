import { convertFileSrc, invoke } from "@tauri-apps/api/core";

// Windows (WebView2) uses Tauri's asset protocol via convertFileSrc.
// Linux (WebKitGTK) and macOS (WKWebView) can't — see VideoGrid.tsx
// for the full rationale — so they run a loopback HTTP server and
// get a non-zero videoPort from the backend.
export function videoSrcFor(filePath: string, videoPort: number | null): string {
  if (videoPort && videoPort > 0) {
    return `http://127.0.0.1:${videoPort}${encodeURI(filePath)}`;
  }
  return convertFileSrc(filePath);
}

export function isAviPath(filePath: string): boolean {
  return /\.avi$/i.test(filePath);
}

// Deduplicate concurrent requests (including React StrictMode). Completed
// requests aren't retained because the backend may evict cached files.
const pendingAvi = new Map<string, Promise<string>>();

export function prepareAviPlayback(filePath: string): Promise<string> {
  const existing = pendingAvi.get(filePath);
  if (existing) return existing;
  const request = invoke<string>("prepare_avi_playback", { path: filePath })
    .finally(() => pendingAvi.delete(filePath));
  pendingAvi.set(filePath, request);
  return request;
}
