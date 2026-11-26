import type { DownloadTarget } from "./bindings/DownloadTarget";

/** What the Add a machine section calls each build. */
export const TARGET_LABELS: Record<DownloadTarget, string> = {
  "linux-x86_64": "Linux",
  "windows-x86_64": "Windows",
  "macos-aarch64": "macOS (Apple silicon)",
};

/** Where a build downloads from (`GET /api/machines/download/{target}`), under the API root. */
export function downloadPath(target: DownloadTarget): string {
  return `/api/machines/download/${target}`;
}

/**
 * The offered build for the computer this browser runs on, going by its user agent: null for a
 * phone, ARM Linux or anything else no build is for. A Mac's browser says Intel either way, so a
 * Mac is taken to be Apple silicon, as every new Mac since 2023 is. A guess, which the page lets the
 * person change: the computer they add may not be the one they're browsing on.
 */
export function guessTarget(userAgent: string, offered: readonly DownloadTarget[]): DownloadTarget | null {
  const guess: DownloadTarget | null = /Windows/.test(userAgent)
    ? "windows-x86_64"
    : /Macintosh/.test(userAgent)
      ? "macos-aarch64"
      : /Linux/.test(userAgent) && !/Android|aarch64|arm/i.test(userAgent)
        ? "linux-x86_64"
        : null;
  return guess !== null && offered.includes(guess) ? guess : null;
}

/**
 * The command block for joining with `code`: with a build, a line that downloads it into the
 * current folder with the code (which the download doesn't use up), then the join, run from
 * there; with none, the join alone, for a program already installed. A Mac's lines are Linux's:
 * curl doesn't mark what it saves as downloaded, so Gatekeeper doesn't stop it. Windows' lines
 * work in PowerShell and cmd alike: `curl.exe` (not PowerShell's `curl` alias) has come with
 * Windows 10 since 1803.
 */
export function joinLines(target: DownloadTarget | null, origin: string, code: string): string {
  const join = `join ${origin} ${code}`;
  if (target === null) return `director-machine ${join}`;
  const file = target === "windows-x86_64" ? "director-machine.exe" : "director-machine";
  const download = `-fLo ${file} -H "Authorization: Bearer ${code}" ${origin}${downloadPath(target)}`;
  return target === "windows-x86_64"
    ? `curl.exe ${download}\n.\\${file} ${join}`
    : `curl ${download} && chmod +x ${file}\n./${file} ${join}`;
}
