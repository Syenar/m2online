# m2online: online play for Majesty 2

Online multiplayer for your own copy of Majesty 2 (Steam, GOG, retail or any other
edition). The game's built-in LAN mode gets carried over the internet, peer to peer.
There's no server to run and no ports to open.

No game files are changed or included. The installer adds two files to your install:
`dinput8.dll` (the hook) and `m2online.ini` (settings). Uninstall removes them again.

## Playing

1. Download `M2OnlineSetup.exe` from [Releases](../../releases) and run it. It finds your
   Majesty 2 install, or asks you to point at the folder that has `Majesty2.exe`.
2. Pick a room code. `PUBLIC` is the open lobby. Any other code (for example `K7QX2M`) is
   private to the friends you share it with.
3. Start the game the usual way, open Multiplayer > **Online: PUBLIC** (the mod puts it
   where the dead Internet/GameSpy button was), then host or join. Multiplayer > LAN goes
   online too.

**Server browser:** [syenar.github.io/m2online](https://syenar.github.io/m2online/) lists open
rooms and who's in them, live. Click Join and the game starts in that room. The open lobby
`PUBLIC` is always listed. A private room is listed only if you add `listed=1` to
`m2online.ini`.

**Updates:** from 0.4.0 on, when the game starts the mod checks this repository's newest
release and, if there's a newer one, downloads it (checked against GitHub's SHA-256) and
uses it from the next start. `m2online.log` says what happened. Set `update=0` in
`m2online.ini` to turn that off; the setup's "Update" option does the same on demand.

Run the setup again to change your room or name, or to uninstall. Windows SmartScreen
may warn because the exe isn't code-signed: click "More info" > "Run anyway".

If something goes wrong, `m2online.log` in the game folder says what happened. Set
`verbose=1` in `m2online.ini` for a packet-level log.

## How it works

- **Hook** (`hook/`, Rust, 32-bit DLL). Windows loads it as `dinput8.dll` next to
  `Majesty2.exe`, and it passes every DirectInput call through to the real system DLL. It
  patches the Winsock imports of the game's `net.dll` (`sendto`, `recvfrom`, `bind`,
  `GetAdaptersInfo`):
  - Each player gets a virtual LAN address `10.77.0.N`, and the game is told that this is
    its IP.
  - LAN broadcasts (the game list) go to everyone in the room.
- **Menu** (`hook/src/menu.rs`). At start-up the hook reads the game's own
  `menu_multiplayer.xml` from its resource pak, points the Internet button at the LAN
  screen, labels it "Online: ROOM", and writes the result to `resource.mod`, where the game
  takes loose override files. The file is marked as generated; uninstalling removes it,
  and the hook never overwrites a menu file that isn't its own.
  - Packets to `10.77.0.N` go straight to that player over a hole-punched UDP path.
  - Incoming packets reach the game on loopback, with the sender rewritten to
    `10.77.0.N`.
- **Finding each other** (`hook/src/signal.rs`). Public STUN servers tell each player its
  public address. Free public MQTT brokers (HiveMQ, EMQX, Mosquitto, all used at once)
  serve as a bulletin board. Each player posts an encrypted note with its address, under
  a topic derived from the room code. Only players with the same room code can read the
  notes, and game traffic never goes through the brokers.
- **Server browser** (`docs/index.html`, served by GitHub Pages). Each player also posts a
  small plain note (name, room if listed, player count) to a shared lobby topic. The page
  reads it over MQTT-over-WebSocket. Its Join buttons are `m2online://join/ROOM` links,
  which the installer registers. They set the room in `m2online.ini` and start the game.
- **Optional relay** (`relay/relay.ts`, Bun). If two players' routers are both strict
  (symmetric NAT, which some VPNs such as Cloudflare WARP cause), a direct path may not
  form. Anyone can then run the relay on a reachable machine and set `relay=host:27777`
  in `m2online.ini`. Players then go direct where possible and through the relay
  otherwise.
- **Installer** (`installer/installer.ts`, Bun, compiled into `M2OnlineSetup.exe`). It
  finds Steam (every library), GOG and registered installs, backs up any existing
  `dinput8.dll`, and installs, reconfigures or uninstalls the mod.
- **Tester** (`tester/`). Simulates two players against the hook DLL, so the tunnel can
  be tested without the game.

## Building

```
cd hook && cargo build --release      # needs: rustup target add i686-pc-windows-msvc
cd hook && cargo test
cd installer && bun build --compile --target=bun-windows-x64 installer.ts --outfile ../dist/M2OnlineSetup.exe
cd relay && bun build --compile --target=bun-linux-x64 relay.ts --outfile ../dist/m2online-relay-linux
```

## Releasing

Attach `m2online.dll` (the hook as built, `hook/target/i686-pc-windows-msvc/release/m2online.dll`)
to every release next to `M2OnlineSetup.exe`, and bump the version in `hook/Cargo.toml`
and `installer/installer.ts`. The in-game updater and the setup's Update option download
that DLL from the newest release, pre-releases included.
