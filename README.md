# m2online: online play for Majesty 2 Collection

Online multiplayer for your own copy of Majesty 2. The game's built-in LAN mode gets
carried over the internet. Players connect peer to peer when their routers allow it, and
fall back to a relay server when they don't, the same model GTA Online uses.

No game files are changed or shipped. The installer adds two files to your install:
`dinput8.dll` (the hook) and `m2online.ini` (settings). Uninstall removes them.

## How it works

- `hook/` (Rust, 32-bit DLL). Windows loads it as `dinput8.dll` next to `Majesty2.exe`, and it
  forwards every DirectInput call to the real system DLL. On load it patches `net.dll`'s
  Winsock imports (`sendto`, `recvfrom`, `bind`, `GetAdaptersInfo`):
  - Every player in a room gets a virtual address `10.77.0.N`. The game is told that this is
    its IP address.
  - LAN broadcasts (game discovery) go to everyone in the room.
  - Packets to `10.77.0.N` are sent straight to that player over a hole-punched UDP path, or
    through the relay when no direct path works.
  - Incoming packets are handed to the game on loopback, and the sender address is
    rewritten to the player's `10.77.0.N`.
- `relay/relay.ts` (Bun). Handles rooms, gives out virtual addresses, shares player
  endpoints so peers can hole-punch, and forwards packets when needed. Uses one UDP port
  (default 27777).
- `installer/installer.ts` (Bun, compiled into `M2OnlineSetup.exe`). Finds the Steam install,
  backs up any existing `dinput8.dll`, and installs, reconfigures or uninstalls the mod.
- `tester/`. Simulates two players against the hook DLL to test the tunnel without the game.

## Playing

1. Someone runs the relay on a machine everyone can reach: `m2online-relay-linux` or
   `m2online-relay.exe` (or `bun relay/relay.ts`). Open UDP port 27777.
2. Every player runs `M2OnlineSetup.exe` and enters the relay address (`host:27777`), the
   same room code, and a name.
3. Start the game normally, open Multiplayer > LAN, then host or join.

If something goes wrong, `m2online.log` in the game folder says what happened. Set
`verbose=1` in `m2online.ini` for a packet-level log.

## Building

```
cd hook && cargo build --release            # needs: rustup target add i686-pc-windows-msvc
cd installer && bun build --compile --target=bun-windows-x64 installer.ts --outfile ../dist/M2OnlineSetup.exe
cd relay && bun build --compile --target=bun-linux-x64 relay.ts --outfile ../dist/m2online-relay-linux
```
To bake in a default relay, set `M2ONLINE_DEFAULT_RELAY=host:port` when building the installer.
