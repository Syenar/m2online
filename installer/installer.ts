// m2online installer for Majesty 2 Collection (Bun, compiled to a single .exe).
// It only adds the mod's own files to the player's existing install:
//   dinput8.dll      the online-play hook (a pass-through proxy for the system dinput8.dll)
//   m2online.ini     relay address, room code and player name
// Any dinput8.dll that was already there is kept as dinput8.dll.m2online-backup and put
// back on uninstall. No game files are modified or shipped.
//
//   M2OnlineSetup.exe                       interactive menu
//   M2OnlineSetup.exe install [--dir D] [--relay host:port] [--room CODE] [--name NAME]
//   M2OnlineSetup.exe uninstall [--dir D]

import { existsSync, readFileSync, writeFileSync, copyFileSync, renameSync, unlinkSync } from "node:fs";
import { join } from "node:path";
// Embedded into the compiled exe by `bun build --compile`.
import hookPath from "../hook/target/i686-pc-windows-msvc/release/m2online.dll" with { type: "file" };

const VERSION = "0.1.0";
const DEFAULT_RELAY = process.env.M2ONLINE_DEFAULT_RELAY ?? ""; // baked in at build time
const GAME_FOLDER = "Majesty 2 Collection";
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

function findGameDirs(): string[] {
  const found = new Set<string>();
  for (const root of steamRoots()) {
    const libs = [root];
    const vdf = join(root, "steamapps", "libraryfolders.vdf");
    if (existsSync(vdf)) {
      for (const m of readFileSync(vdf, "utf8").matchAll(/"path"\s+"([^"]+)"/g)) libs.push(m[1]!.replace(/\\\\/g, "\\"));
    }
    for (const lib of libs) {
      const d = join(lib, "steamapps", "common", GAME_FOLDER);
      if (existsSync(join(d, "Majesty2.exe"))) found.add(d);
    }
  }
  if (existsSync(join(process.cwd(), "Majesty2.exe"))) found.add(process.cwd());
  return [...found];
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

function writeIni(dir: string, cfg: { relay: string; room: string; name: string }) {
  const text = [
    "# Majesty 2 online play (m2online). Everyone who wants to play together uses the",
    "# same relay and the same room code, then uses Multiplayer > LAN in the game.",
    `relay=${cfg.relay}`,
    `room=${cfg.room}`,
    `name=${cfg.name}`,
    "# set enabled=0 to play plain LAN without the online relay",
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
  if (d) { if (!existsSync(join(d, "Majesty2.exe"))) throw new Error(`Majesty2.exe not found in ${d}`); return d; }
  const dirs = findGameDirs();
  if (dirs.length === 1) return dirs[0]!;
  if (dirs.length > 1) {
    dirs.forEach((x, i) => console.log(`  ${i + 1}) ${x}`));
    return dirs[Number(ask("Which install", "1")) - 1] ?? dirs[0]!;
  }
  const manual = ask("Could not find Majesty 2 Collection. Paste the folder that contains Majesty2.exe");
  if (!existsSync(join(manual, "Majesty2.exe"))) throw new Error(`Majesty2.exe not found in ${manual}`);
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
    relay: flag("relay") ?? (interactive ? ask("Relay server (host:port)", old.relay || DEFAULT_RELAY) : old.relay || DEFAULT_RELAY),
    room: (flag("room") ?? (interactive ? ask("Room code (share it with your friends)", old.room || randomRoom()) : old.room || randomRoom())).toUpperCase(),
    name: flag("name") ?? (interactive ? ask("Your player name", old.name || process.env.USERNAME || "Player") : old.name || process.env.USERNAME || "Player"),
  };
  if (!cfg.relay) throw new Error("A relay server address is required (host:port).");

  const target = join(dir, "dinput8.dll");
  const backup = target + ".m2online-backup";
  if (existsSync(target) && !isOurs(target) && !existsSync(backup)) {
    renameSync(target, backup);
    console.log(`Kept your existing dinput8.dll as ${backup}`);
  }
  writeFileSync(target, new Uint8Array(await Bun.file(hookPath).arrayBuffer()));
  writeIni(dir, cfg);
  console.log(`\nInstalled m2online ${VERSION} into ${dir}`);
  console.log(`  relay: ${cfg.relay}\n  room:  ${cfg.room}\n  name:  ${cfg.name}`);
  console.log("\nStart the game normally (Steam is fine), go to Multiplayer > LAN, and host or join.");
  console.log("Everyone in the same room code shows up as if they were on your LAN.");
}

function uninstall(dir: string) {
  if (gameRunning()) throw new Error("Majesty 2 is running. Close it and try again.");
  const target = join(dir, "dinput8.dll");
  const backup = target + ".m2online-backup";
  if (isOurs(target)) unlinkSync(target);
  if (existsSync(backup)) renameSync(backup, target);
  for (const f of ["m2online.ini", "m2online.log"]) if (existsSync(join(dir, f))) unlinkSync(join(dir, f));
  console.log(`Removed m2online from ${dir}. The game is back to stock.`);
}

async function main() {
  console.log(`Majesty 2 online play (m2online) ${VERSION}\n`);
  let cmd = args[0];
  const interactive = !cmd;
  const dir = pickDir();
  console.log(`Game folder: ${dir}`);
  console.log(`Status: ${isOurs(join(dir, "dinput8.dll")) ? "installed" : "not installed"}\n`);
  if (!cmd) {
    console.log("  1) Install or change settings\n  2) Uninstall\n  3) Quit");
    cmd = { "1": "install", "2": "uninstall" }[ask("Choose", "1")] ?? "quit";
  }
  if (cmd === "install") await install(dir, interactive);
  else if (cmd === "uninstall") uninstall(dir);
}

try {
  await main();
} catch (e) {
  console.error(`\nError: ${(e as Error).message}`);
  process.exitCode = 1;
}
if (!args.length) prompt("\nPress Enter to close.");
