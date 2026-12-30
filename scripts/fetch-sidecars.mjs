// Fetch the small external binaries Cortex shells out to and place them as
// Tauri sidecars (src-tauri/binaries/<name>-<target-triple>[.exe]) so they ship
// inside the installer — the user never has to install them by hand.
//
// Bundled here (a single file on every platform):
//   • yt-dlp  — YouTube ingest + music streaming
// (poppler / ffmpeg / mpv are deliberately NOT bundled — see README/Trello.)
//
// Idempotent: skips a binary that's already present. Runs before `tauri dev`
// and `tauri build` (wired into beforeDev/BuildCommand) so local Linux dev keeps
// working, and runs per-platform in CI. The target triple is taken from
// SIDECAR_TARGET (set per matrix entry in CI) or the host's rustc triple.

import { execSync } from "node:child_process";
import { mkdirSync, existsSync, chmodSync, writeFileSync } from "node:fs";
import { join, dirname } from "node:path";
import { fileURLToPath } from "node:url";

const ROOT = join(dirname(fileURLToPath(import.meta.url)), "..");
const OUT = join(ROOT, "src-tauri", "binaries");

function hostTriple() {
  try {
    const out = execSync("rustc -vV", { encoding: "utf8" });
    const m = out.match(/host:\s*(\S+)/);
    if (m) return m[1];
  } catch {}
  // Fallback from Node's platform/arch if rustc isn't on PATH.
  const arch = process.arch === "arm64" ? "aarch64" : "x86_64";
  if (process.platform === "win32") return `${arch}-pc-windows-msvc`;
  if (process.platform === "darwin") return `${arch}-apple-darwin`;
  return `${arch}-unknown-linux-gnu`;
}

const triple = process.env.SIDECAR_TARGET || hostTriple();
const isWin = triple.includes("windows");
const isMac = triple.includes("apple-darwin");
const isArm = triple.startsWith("aarch64");
const exe = isWin ? ".exe" : "";

// Per-tool download recipe for the resolved triple.
function recipes() {
  // yt-dlp ships ready-to-run single binaries.
  const ytdlp = {
    name: "yt-dlp",
    url: isWin
      ? "https://github.com/yt-dlp/yt-dlp/releases/latest/download/yt-dlp.exe"
      : isMac
        ? "https://github.com/yt-dlp/yt-dlp/releases/latest/download/yt-dlp_macos"
        : isArm
          ? "https://github.com/yt-dlp/yt-dlp/releases/latest/download/yt-dlp_linux_aarch64"
          : "https://github.com/yt-dlp/yt-dlp/releases/latest/download/yt-dlp_linux",
  };

  return [ytdlp];
}

async function download(url, dest) {
  const res = await fetch(url, { redirect: "follow" });
  if (!res.ok) throw new Error(`${res.status} ${res.statusText} for ${url}`);
  const buf = Buffer.from(await res.arrayBuffer());
  writeFileSync(dest, buf);
}

async function main() {
  mkdirSync(OUT, { recursive: true });
  console.log(`[sidecars] target triple: ${triple}`);
  for (const r of recipes()) {
    const final = join(OUT, `${r.name}-${triple}${exe}`);
    if (existsSync(final)) {
      console.log(`[sidecars] ${r.name} already present — skipping`);
      continue;
    }
    console.log(`[sidecars] fetching ${r.name} ← ${r.url}`);
    await download(r.url, final);
    if (!isWin) chmodSync(final, 0o755);
    console.log(`[sidecars] → ${final}`);
  }
  console.log("[sidecars] done");
}

main().catch((e) => {
  console.error(`[sidecars] FAILED: ${e.message}`);
  process.exit(1);
});
