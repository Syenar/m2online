// m2online installer for Majesty 2, any edition (Bun, compiled to a single .exe).
// It only adds the mod's own files to the player's existing install:
//   dinput8.dll      the online-play hook (a pass-through proxy for the system dinput8.dll)
//   m2online.ini     room code, player name (and an optional relay address)
// Any dinput8.dll that was already there is kept as dinput8.dll.m2online-backup and put
// back on uninstall. No game files are modified or shipped.
//
//   M2OnlineSetup.exe                       interactive menu
//   M2OnlineSetup.exe install [--dir D] [--relay host:port] [--room CODE] [--name NAME]
//   M2OnlineSetup.exe update [--dir D]      install the newest release from GitHub
//   M2OnlineSetup.exe uninstall [--dir D]

import { existsSync, readFileSync, writeFileSync, renameSync, unlinkSync, readdirSync } from "node:fs";
import { join, dirname } from "node:path";
import { createHash } from "node:crypto";
// Embedded into the compiled exe by `bun build --compile`.
import hookPath from "../hook/target/i686-pc-windows-msvc/release/m2online.dll" with { type: "file" };

const VERSION = "0.4.2";
const REPO = "Syenar/m2online";
const DEFAULT_RELAY = process.env.M2ONLINE_DEFAULT_RELAY ?? ""; // optional, baked in at build time
const MARKER = "m2online"; // our DLL contains this string; used to recognise our own file

const args = process.argv.slice(2);
const flag = (n: string) => { const i = args.indexOf(`--${n}`); return i >= 0 ? args[i + 1] : undefined; };

function steamRoots(): string[] {
  const roots: string[] = [];
  for (const key of ["HKCU\\Software\\Valve\\Steam", "HKLM\\SOFTWARE\\WOW6432Node\\Valve\\Steam"]) {
    const r = Bun.spawnSync(["reg", "query", key]);
    const out = r.stdout.toString();
    const m = out.match(/(?:SteamPath|InstallPath)\s+REG_SZ\s+(.+)/g) ?? [];
    for (const line of m) roots.push(line.replace(/.*REG_SZ\s+/, "").trim().replace(/\//g, "\\"));
  }
  return [...new Set(roots)];
}

const isGameDir = (d: string) => !!d && existsSync(join(d, "Majesty2.exe")) && existsSync(join(d, "net.dll"));

function regValues(key: string, recursive = false): string {
  const r = Bun.spawnSync(["reg", "query", key, ...(recursive ? ["/s"] : [])]);
  return r.stdout.toString();
}

/// Finds Majesty 2 installs: Steam (any library, either Steam edition), GOG, retail and
/// other installers that register an uninstall entry, plus the usual folders.
function findGameDirs(): string[] {
  const found = new Set<string>();
  const add = (d: string) => { d = d.trim().replace(/[\\/]+$/, ""); if (isGameDir(d)) found.add(d); };

  // Steam: every library, every folder under steamapps\common that has Majesty2.exe
  for (const root of steamRoots()) {
    const libs = [root];
    const vdf = join(root, "steamapps", "libraryfolders.vdf");
    if (existsSync(vdf)) {
      for (const m of readFileSync(vdf, "utf8").matchAll(/"path"\s+"([^"]+)"/g)) libs.push(m[1]!.replace(/\\\\/g, "\\"));
    }
    for (const lib of libs) {
      const common = join(lib, "steamapps", "common");
      if (!existsSync(common)) continue;
      for (const sub of readdirSync(common)) if (/majesty/i.test(sub)) add(join(common, sub));
    }
  }
  // GOG Galaxy / GOG offline installers
  for (const key of ["HKLM\\SOFTWARE\\WOW6432Node\\GOG.com\\Games", "HKLM\\SOFTWARE\\GOG.com\\Games"]) {
    const out = regValues(key, true);
    for (const block of out.split(/\r?\n\r?\n/)) {
      if (!/majesty\s*2/i.test(block)) continue;
      for (const m of block.matchAll(/^\s*(?:path|exe|workingDir)\s+REG_SZ\s+(.+)$/gim)) add(m[1]!.replace(/\\[^\\]*\.exe$/i, ""));
    }
  }
  // Anything with an uninstall entry (retail discs, other stores, repacks)
  for (const key of [
    "HKLM\\SOFTWARE\\WOW6432Node\\Microsoft\\Windows\\CurrentVersion\\Uninstall",
    "HKLM\\SOFTWARE\\Microsoft\\Windows\\CurrentVersion\\Uninstall",
    "HKCU\\SOFTWARE\\Microsoft\\Windows\\CurrentVersion\\Uninstall",
  ]) {
    for (const block of regValues(key, true).split(/\r?\n\r?\n/)) {
      if (!/DisplayName\s+REG_SZ\s+.*majesty\s*2/i.test(block)) continue;
      const loc = block.match(/InstallLocation\s+REG_SZ\s+(.+)/i);
      if (loc) add(loc[1]!);
    }
  }
  // Usual folders, and wherever the installer itself was started from
  for (const base of [process.env["ProgramFiles(x86)"], process.env.ProgramFiles, "C:\\Games", "D:\\Games", "C:\\GOG Games", "D:\\GOG Games"]) {
    if (!base || !existsSync(base)) continue;
    for (const sub of ["Majesty 2", "Majesty 2 Collection", "Paradox Interactive\\Majesty 2", "1C Company\\Majesty 2"]) add(join(base, sub));
  }
  add(process.cwd());
  add(dirname(process.execPath));
  return [...found];
}

/// Windows folder picker, for installs we couldn't find.
function browseForFolder(): string {
  const ps = [
    "Add-Type -AssemblyName System.Windows.Forms;",
    "$d = New-Object System.Windows.Forms.FolderBrowserDialog;",
    "$d.Description = 'Select your Majesty 2 folder (the one that contains Majesty2.exe)';",
    "if ($d.ShowDialog() -eq 'OK') { $d.SelectedPath }",
  ].join(" ");
  const r = Bun.spawnSync(["powershell", "-NoProfile", "-STA", "-Command", ps]);
  return r.stdout.toString().trim();
}
function isOurs(file: string) {
  return existsSync(file) && readFileSync(file).includes(Buffer.from(MARKER));
}

function readIni(dir: string): Record<string, string> {
  const f = join(dir, "m2online.ini");
  const out: Record<string, string> = {};
  if (existsSync(f)) for (const l of readFileSync(f, "utf8").split(/\r?\n/)) {
    const m = l.match(/^\s*([a-z0-9_]+)\s*=\s*(.*)$/i); if (m) out[m[1]!.toLowerCase()] = m[2]!.trim();
  }
  return out;
}

function writeIni(dir: string, cfg: { relay: string; room: string; name: string; listed?: string; update?: string }) {
  const text = [
    "# Majesty 2 online play (m2online). Everyone with the same room code sees each",
    "# other's games under Multiplayer > LAN. Room PUBLIC is the open lobby.",
    "# No server is needed. Optional: relay=host:port to use your own relay server.",
    `relay=${cfg.relay}`,
    `room=${cfg.room}`,
    `name=${cfg.name}`,
    "# listed=1 shows your room in the server browser (PUBLIC is always listed)",
    `listed=${cfg.listed ?? ""}`,
    "# update=0 stops the game from installing new versions of the mod by itself",
    `update=${cfg.update ?? "1"}`,
    "# set enabled=0 to play plain LAN only",
    "enabled=1",
    "verbose=0",
    "",
  ].join("\r\n");
  writeFileSync(join(dir, "m2online.ini"), text);
}

function ask(q: string, def = ""): string {
  const a = prompt(def ? `${q} [${def}]:` : `${q}:`);
  return (a ?? "").trim() || def;
}

function randomRoom() {
  const abc = "ABCDEFGHJKLMNPQRSTUVWXYZ23456789";
  return Array.from(crypto.getRandomValues(new Uint8Array(6)), (b) => abc[b % abc.length]).join("");
}

function pickDir(): string {
  const d = flag("dir");
  if (d) { if (!isGameDir(d)) throw new Error(`Majesty2.exe and net.dll not found in ${d}`); return d; }
  const dirs = findGameDirs();
  if (dirs.length === 1) return dirs[0]!;
  if (dirs.length > 1) {
    dirs.forEach((x, i) => console.log(`  ${i + 1}) ${x}`));
    return dirs[Number(ask("Which install", "1")) - 1] ?? dirs[0]!;
  }
  console.log("Could not find Majesty 2 automatically. Pick the folder that contains Majesty2.exe.");
  let manual = browseForFolder();
  if (!manual) manual = ask("Or paste the folder path here");
  if (!isGameDir(manual)) throw new Error(`Majesty2.exe and net.dll not found in ${manual}`);
  return manual;
}

function gameRunning() {
  const r = Bun.spawnSync(["tasklist", "/FI", "IMAGENAME eq Majesty2.exe", "/NH"]);
  return r.stdout.toString().toLowerCase().includes("majesty2.exe");
}

async function install(dir: string, interactive: boolean) {
  if (gameRunning()) throw new Error("Majesty 2 is running. Close it and try again.");
  const old = readIni(dir);
  const cfg = {
    relay: flag("relay") ?? old.relay ?? DEFAULT_RELAY,
    room: (flag("room") ?? (interactive
      ? ask("Room code (PUBLIC = open lobby; type any code, e.g. " + randomRoom() + ", to play only with friends who use it)", old.room || "PUBLIC")
      : old.room || "PUBLIC")).toUpperCase(),
    name: flag("name") ?? (interactive ? ask("Your player name", old.name || process.env.USERNAME || "Player") : old.name || process.env.USERNAME || "Player"),
  };

  putHook(dir, new Uint8Array(await Bun.file(hookPath).arrayBuffer()));
  writeIni(dir, { ...cfg, listed: old.listed, update: old.update });
  registerJoinLinks(dir);
  console.log(`\nInstalled m2online ${VERSION} into ${dir}`);
  console.log(`  room:  ${cfg.room}\n  name:  ${cfg.name}${cfg.relay ? `\n  relay: ${cfg.relay}` : ""}`);
  console.log("\nStart the game normally, go to Multiplayer > LAN, and host or join.");
  console.log("Everyone with the same room code shows up as if they were on your LAN. No ports to open.");
  console.log("Server browser: https://syenar.github.io/m2online/ (its Join buttons now work on this PC).");
  console.log("The mod updates itself from GitHub when the game starts. Run this setup again to change room or name, or to uninstall.");
}

function putHook(dir: string, bytes: Uint8Array) {
  const target = join(dir, "dinput8.dll");
  const backup = target + ".m2online-backup";
  if (existsSync(target) && !isOurs(target) && !existsSync(backup)) {
    renameSync(target, backup);
    console.log(`Kept your existing dinput8.dll as ${backup}`);
  }
  writeFileSync(target, bytes);
}

// ------------------------------------------------------------------ updates
// The game updates the mod by itself when it starts (hook/src/update.rs). This does the
// same on demand. Every release attaches m2online.dll for that.

type Release = { tag_name: string; assets: { name: string; browser_download_url: string; digest?: string | null }[] };

const parseVersion = (v: string) => v.replace(/^v/i, "").split(/[.\-+]/).slice(0, 3).map((x) => Number(x) || 0);
const newer = (a: string, b: string) => {
  const x = parseVersion(a), y = parseVersion(b);
  for (let i = 0; i < 3; i++) if ((x[i] ?? 0) !== (y[i] ?? 0)) return (x[i] ?? 0) > (y[i] ?? 0);
  return false;
};

/// The version of the installed hook, from the version string it carries.
function installedVersion(dir: string): string | null {
  const f = join(dir, "dinput8.dll");
  if (!isOurs(f)) return null;
  const m = readFileSync(f).toString("latin1").match(/m2online\/(\d+\.\d+\.\d+)/);
  return m ? m[1]! : null;
}

async function update(dir: string) {
  if (gameRunning()) throw new Error("Majesty 2 is running. Close it and try again (the game also updates the mod by itself when it starts).");
  // Newest release, pre-releases included (that's how this project ships).
  const res = await fetch(`https://api.github.com/repos/${REPO}/releases?per_page=5`, { headers: { Accept: "application/vnd.github+json" } });
  if (!res.ok) throw new Error(`GitHub answered ${res.status}`);
  const rel = ((await res.json()) as Release[])[0];
  if (!rel) { console.log("No releases yet."); return; }
  const have = installedVersion(dir) ?? "0.0.0";
  console.log(`Installed: ${installedVersion(dir) ?? "unknown"}   Latest: ${rel.tag_name}`);
  if (!newer(rel.tag_name, have)) { console.log("You have the latest version."); return; }
  const asset = rel.assets.find((a) => a.name === "m2online.dll");
  if (!asset) throw new Error(`release ${rel.tag_name} has no m2online.dll; download M2OnlineSetup.exe from it instead`);
  const bytes = new Uint8Array(await (await fetch(asset.browser_download_url)).arrayBuffer());
  const want = asset.digest?.replace(/^sha256:/, "").toLowerCase();
  if (want && createHash("sha256").update(bytes).digest("hex") !== want) throw new Error("download is damaged (checksum mismatch)");
  if (!Buffer.from(bytes).includes(Buffer.from(MARKER))) throw new Error("download is not an m2online DLL");
  putHook(dir, bytes);
  console.log(`Updated to ${rel.tag_name}.`);
}

// ------------------------------------------------------------------ server browser links
// The server browser's Join buttons are m2online://join/ROOM links. They run a small
// script in the game folder that sets the room in m2online.ini and starts the game.

const JOIN_SCRIPT = "m2online-join.ps1";

const joinScript = (dir: string) => `# m2online: handles m2online://join/ROOM links from the server browser.
param([string]$Link)
$dir = '${dir.replace(/'/g, "''")}'
Add-Type -AssemblyName System.Windows.Forms
if ($Link -notmatch '^m2online://join/([A-Za-z0-9_-]{1,16})/?(\\?listed=1)?$') {
  [System.Windows.Forms.MessageBox]::Show("Not a valid m2online link: $Link", "m2online") | Out-Null; exit 1
}
$room = $Matches[1].ToUpper(); $listed = [bool]$Matches[2]
if (Get-Process Majesty2 -ErrorAction SilentlyContinue) {
  [System.Windows.Forms.MessageBox]::Show("Close Majesty 2 first, then click Join again.", "m2online") | Out-Null; exit 1
}
$ini = Join-Path $dir 'm2online.ini'
$lines = if (Test-Path $ini) { @(Get-Content $ini) } else { @() }
$lines = @($lines | Where-Object { $_ -notmatch '^\\s*(room|listed)\\s*=' })
$lines += "room=$room"
$lines += "listed=$(if ($listed -or $room -eq 'PUBLIC') { 1 } else { '' })"
Set-Content -Path $ini -Value $lines
Start-Process -FilePath (Join-Path $dir 'Majesty2.exe') -WorkingDirectory $dir
`;

function registerJoinLinks(dir: string) {
  writeFileSync(join(dir, JOIN_SCRIPT), joinScript(dir));
  const base = "HKCU\\Software\\Classes\\m2online";
  const cmd = `powershell.exe -NoProfile -ExecutionPolicy Bypass -WindowStyle Hidden -File "${join(dir, JOIN_SCRIPT)}" "%1"`;
  Bun.spawnSync(["reg", "add", base, "/ve", "/d", "URL:m2online", "/f"]);
  Bun.spawnSync(["reg", "add", base, "/v", "URL Protocol", "/d", "", "/f"]);
  Bun.spawnSync(["reg", "add", `${base}\\shell\\open\\command`, "/ve", "/d", cmd, "/f"]);
}

function uninstall(dir: string) {
  if (gameRunning()) throw new Error("Majesty 2 is running. Close it and try again.");
  const target = join(dir, "dinput8.dll");
  const backup = target + ".m2online-backup";
  if (isOurs(target)) unlinkSync(target);
  if (existsSync(backup)) renameSync(backup, target);
  for (const f of ["m2online.ini", "m2online.log", "m2online-update.txt", "dinput8.dll.old", "dinput8.dll.new", JOIN_SCRIPT]) if (existsSync(join(dir, f))) unlinkSync(join(dir, f));
  // The Online button: a menu override the mod writes into resource.mod, marked as ours.
  const menu = join(dir, "resource.mod", "interface", "enGUIne", "Skins", "General", "Windows", "menu_multiplayer.xml");
  if (existsSync(menu) && readFileSync(menu, "utf8").slice(0, 256).includes("m2online: generated")) unlinkSync(menu);
  Bun.spawnSync(["reg", "delete", "HKCU\\Software\\Classes\\m2online", "/f"]);
  console.log(`Removed m2online from ${dir}. The game is back to stock.`);
}

async function main() {
  console.log(`Majesty 2 online play (m2online) ${VERSION}\n`);
  let cmd = args[0];
  const interactive = !cmd;
  const dir = pickDir();
  console.log(`Game folder: ${dir}`);
  const v = installedVersion(dir);
  console.log(`Status: ${v ? `installed (${v})` : isOurs(join(dir, "dinput8.dll")) ? "installed" : "not installed"}\n`);
  if (!cmd) {
    console.log("  1) Install or change settings\n  2) Update to the newest version\n  3) Uninstall\n  4) Quit");
    cmd = { "1": "install", "2": "update", "3": "uninstall" }[ask("Choose", "1")] ?? "quit";
  }
  if (cmd === "install") await install(dir, interactive);
  else if (cmd === "update") await update(dir);
  else if (cmd === "uninstall") uninstall(dir);
}

try {
  await main();
} catch (e) {
  console.error(`\nError: ${(e as Error).message}`);
  process.exitCode = 1;
}
if (!args.length) prompt("\nPress Enter to close.");
