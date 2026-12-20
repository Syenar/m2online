//! m2online: online play for Majesty 2's LAN mode.
//!
//! Loaded into Majesty2.exe (as a Miles .asi plugin, or by the launcher). It patches
//! net.dll's Winsock imports so that the game's LAN traffic is carried over the internet:
//! every player gets a virtual address 10.77.0.N, LAN broadcasts go to everyone in the
//! room, and packets go straight to the other player when a direct (hole-punched) path
//! works, or through the relay server when it doesn't.

#![allow(clippy::missing_safety_doc)]

use std::collections::HashMap;
use std::ffi::c_void;
use std::fs::{File, OpenOptions};
use std::io::Write;
use std::net::{Ipv4Addr, SocketAddr, SocketAddrV4, ToSocketAddrs, UdpSocket};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU32, AtomicU8, AtomicUsize, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

mod proto;
mod signal;
mod update;
mod lanhost;
mod menu;
mod display;
use proto::*;

// ---------------------------------------------------------------- FFI

type Socket = usize;

#[repr(C)]
#[derive(Clone, Copy)]
struct SockAddrIn {
    family: u16,
    port: u16, // network byte order
    addr: [u8; 4],
    zero: [u8; 8],
}

const AF_INET: u16 = 2;

#[link(name = "kernel32")]
extern "system" {
    fn GetModuleHandleA(name: *const u8) -> *mut c_void;
    fn GetProcAddress(h: *mut c_void, name: *const u8) -> *mut c_void;
    fn LoadLibraryA(name: *const u8) -> *mut c_void;
    fn VirtualProtect(addr: *mut c_void, size: usize, new: u32, old: *mut u32) -> i32;
    fn GetModuleHandleExA(flags: u32, name: *const u8, out: *mut *mut c_void) -> i32;
    fn DisableThreadLibraryCalls(h: *mut c_void) -> i32;
}

#[link(name = "ws2_32")]
extern "system" {
    fn getsockname(s: Socket, name: *mut SockAddrIn, namelen: *mut i32) -> i32;
}

type SendToFn = unsafe extern "system" fn(Socket, *const u8, i32, i32, *const SockAddrIn, i32) -> i32;
type RecvFromFn = unsafe extern "system" fn(Socket, *mut u8, i32, i32, *mut SockAddrIn, *mut i32) -> i32;
type BindFn = unsafe extern "system" fn(Socket, *const SockAddrIn, i32) -> i32;
type GetAdaptersInfoFn = unsafe extern "system" fn(*mut u8, *mut u32) -> u32;
type GetHostByNameFn = unsafe extern "system" fn(*const u8) -> *mut c_void;

static ORIG_SENDTO: AtomicUsize = AtomicUsize::new(0);
static ORIG_RECVFROM: AtomicUsize = AtomicUsize::new(0);
static ORIG_BIND: AtomicUsize = AtomicUsize::new(0);
static ORIG_GETADAPTERSINFO: AtomicUsize = AtomicUsize::new(0);
static ORIG_GETHOSTBYNAME: AtomicUsize = AtomicUsize::new(0);

// ---------------------------------------------------------------- logging + config

static LOG: Mutex<Option<File>> = Mutex::new(None);
static START: OnceLock<Instant> = OnceLock::new();

fn game_dir() -> PathBuf {
    std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(|d| d.to_path_buf()))
        .unwrap_or_else(|| PathBuf::from("."))
}

pub(crate) fn log(msg: &str) {
    let t = START.get_or_init(Instant::now).elapsed().as_secs_f32();
    if let Ok(mut g) = LOG.lock() {
        if g.is_none() {
            *g = OpenOptions::new()
                .create(true)
                .write(true)
                .truncate(true)
                .open(std::env::var("M2ONLINE_LOG").map(PathBuf::from).unwrap_or_else(|_| game_dir().join("m2online.log")))
                .ok();
        }
        if let Some(f) = g.as_mut() {
            let _ = writeln!(f, "[{t:9.3}] {msg}");
            let _ = f.flush();
        }
    }
}

macro_rules! logf { ($($a:tt)*) => { log(&format!($($a)*)) } }

struct Config {
    enabled: bool,
    relay: String,
    room: String,
    name: String,
    verbose: bool,
    p2p: bool,
    /// Show this room (code + player names) in the server browser.
    listed: Option<bool>,
    /// Check GitHub for a newer version when the game starts.
    update: bool,
    /// Fullscreen becomes windowed fullscreen, and Alt+Enter toggles a window.
    borderless: bool,
}

/// Room used when none is set: everyone with the mod and no room code meets here, like
/// an internet lobby.
const DEFAULT_ROOM: &str = "PUBLIC";

fn load_config() -> Config {
    let mut c = Config {
        enabled: true,
        relay: String::new(),
        room: String::new(),
        name: std::env::var("USERNAME").unwrap_or_else(|_| "Player".into()),
        verbose: false,
        p2p: true,
        listed: None,
        update: true,
        borderless: true,
    };
    if let Ok(text) = std::fs::read_to_string(game_dir().join("m2online.ini")) {
        for line in text.lines() {
            let line = line.trim();
            if line.starts_with('#') || line.starts_with(';') || line.starts_with('[') {
                continue;
            }
            if let Some((k, v)) = line.split_once('=') {
                let v = v.trim().to_string();
                match k.trim().to_ascii_lowercase().as_str() {
                    "enabled" => c.enabled = v != "0" && !v.eq_ignore_ascii_case("false"),
                    "relay" => c.relay = v,
                    "room" => c.room = v.to_ascii_uppercase(),
                    "name" => c.name = v,
                    "verbose" => c.verbose = v == "1" || v.eq_ignore_ascii_case("true"),
                    "p2p" => c.p2p = v != "0" && !v.eq_ignore_ascii_case("false"),
                    "listed" => c.listed = Some(v == "1" || v.eq_ignore_ascii_case("true")),
                    "update" => c.update = v != "0" && !v.eq_ignore_ascii_case("false"),
                    "borderless" => c.borderless = v != "0" && !v.eq_ignore_ascii_case("false"),
                    _ => {}
                }
            }
        }
    }
    // Environment overrides (handy for testing two clients on one PC).
    if let Ok(v) = std::env::var("M2ONLINE_RELAY") { c.relay = v; }
    if let Ok(v) = std::env::var("M2ONLINE_ROOM") { c.room = v.to_ascii_uppercase(); }
    if let Ok(v) = std::env::var("M2ONLINE_NAME") { c.name = v; }
    if std::env::var("M2ONLINE_P2P").map(|v| v == "0").unwrap_or(false) { c.p2p = false; }
    if let Ok(v) = std::env::var("M2ONLINE_LISTED") { c.listed = Some(v == "1"); }
    if std::env::var("M2ONLINE_UPDATE").map(|v| v == "0").unwrap_or(false) { c.update = false; }
    if c.room.is_empty() {
        c.room = DEFAULT_ROOM.into();
    }
    c
}

static VERBOSE: AtomicU8 = AtomicU8::new(0);
static P2P: AtomicU8 = AtomicU8::new(1);
fn verbose() -> bool { VERBOSE.load(Ordering::Relaxed) != 0 }

// ---------------------------------------------------------------- tunnel state

struct Peer {
    id: u64,
    name: String,
    public: SocketAddrV4,
    lan: SocketAddrV4,
    direct: Option<SocketAddrV4>,
    direct_seen: Instant,
    last_note: Instant,
    warned: bool,
}

/// How players find each other.
enum Mode {
    /// Optional self-hosted relay: assigns addresses and forwards traffic when a direct
    /// path fails.
    Relay(SocketAddrV4),
    /// Default, no server of our own: public MQTT brokers as a meeting point, public
    /// STUN for our public address, and direct P2P only.
    Serverless(&'static signal::Signal),
}

struct Net {
    sock: UdpSocket,
    mode: Mode,
    room: String,
    name: String,
    listed: bool,
    lan_ip: Ipv4Addr,
    peer_id: u64,
    my_vip: AtomicU8,
    token: AtomicU32,
    secret: AtomicU32,
    public: Mutex<Option<SocketAddrV4>>,
    peers: Mutex<HashMap<u8, Peer>>,
    /// (remote vip, remote port) -> loopback socket used to hand packets to the game
    injectors: Mutex<HashMap<(u8, u16), UdpSocket>>,
    /// loopback port of an injector -> (remote vip, remote port)
    inj_by_port: Mutex<HashMap<u16, (u8, u16)>>,
}

static NET: OnceLock<Option<&'static Net>> = OnceLock::new();

fn resolve_v4(host: &str) -> Option<SocketAddrV4> {
    host.to_socket_addrs()
        .ok()
        .and_then(|mut it| it.find_map(|a| match a { SocketAddr::V4(v) => Some(v), _ => None }))
}

fn net() -> Option<&'static Net> {
    *NET.get_or_init(|| {
        let cfg = load_config();
        VERBOSE.store(cfg.verbose as u8, Ordering::Relaxed);
        P2P.store(cfg.p2p as u8, Ordering::Relaxed);
        if !cfg.enabled {
            log("disabled in m2online.ini; game runs as plain LAN");
            return None;
        }
        let peer_id = signal::random_u64();
        let mode = if cfg.relay.is_empty() {
            let sig: &'static signal::Signal = Box::leak(Box::new(signal::Signal::new(&cfg.room)));
            Mode::Serverless(sig)
        } else {
            match resolve_v4(&cfg.relay) {
                Some(a) => Mode::Relay(a),
                None => {
                    logf!("cannot resolve relay '{}'", cfg.relay);
                    return None;
                }
            }
        };
        let sock = match UdpSocket::bind("0.0.0.0:0") {
            Ok(s) => s,
            Err(e) => {
                logf!("cannot open tunnel socket: {e}");
                return None;
            }
        };
        let _ = sock.set_read_timeout(Some(Duration::from_millis(50)));
        // Our LAN address (the one with a route to the internet), for same-network peers.
        let probe: SocketAddr = match &mode {
            Mode::Relay(a) => SocketAddr::V4(*a),
            Mode::Serverless(_) => "8.8.8.8:53".parse().unwrap(),
        };
        let lan_ip = UdpSocket::bind("0.0.0.0:0")
            .and_then(|s| { s.connect(probe)?; s.local_addr() })
            .ok()
            .and_then(|a| match a { SocketAddr::V4(v) => Some(*v.ip()), _ => None })
            .unwrap_or(Ipv4Addr::UNSPECIFIED);
        let serverless = matches!(mode, Mode::Serverless(_));
        let n: &'static Net = Box::leak(Box::new(Net {
            sock,
            mode,
            room: cfg.room.clone(),
            name: cfg.name.clone(),
            // Open lobby is listed by default; private rooms only if the player says so.
            listed: cfg.listed.unwrap_or(cfg.room == DEFAULT_ROOM),
            lan_ip,
            peer_id,
            // Serverless: pick our own address now; clashes are settled as notes arrive.
            my_vip: AtomicU8::new(if serverless { (peer_id % 250) as u8 + 1 } else { 0 }),
            token: AtomicU32::new(0),
            secret: AtomicU32::new(if serverless { signal::room_secret(&cfg.room) } else { 0 }),
            public: Mutex::new(None),
            peers: Mutex::new(HashMap::new()),
            injectors: Mutex::new(HashMap::new()),
            inj_by_port: Mutex::new(HashMap::new()),
        }));
        match &n.mode {
            Mode::Relay(r) => logf!("online play via relay {r}, room {}, name {}", n.room, n.name),
            Mode::Serverless(sig) => {
                logf!(
                    "online play (no server), room {}, name {}, address 10.77.0.{}",
                    n.room, n.name, n.my_vip.load(Ordering::Relaxed)
                );
                sig.start();
            }
        }
        logf!("tunnel socket {}, lan {}", n.sock.local_addr().map(|a| a.to_string()).unwrap_or_default(), lan_ip);
        std::thread::spawn(move || net_thread(n));
        Some(n)
    })
}

fn vip_of(ip: [u8; 4]) -> Option<u8> {
    if ip[0] == VNET[0] && ip[1] == VNET[1] && ip[2] == VNET[2] && ip[3] != 0 && ip[3] != 255 {
        Some(ip[3])
    } else {
        None
    }
}

fn is_broadcast(ip: [u8; 4]) -> bool {
    ip == [255, 255, 255, 255] || ip[3] == 255
}

impl Net {
    fn send_raw(&self, pkt: &[u8], to: SocketAddrV4) {
        let _ = self.sock.send_to(pkt, to);
    }

    fn relay(&self) -> Option<SocketAddrV4> {
        match self.mode {
            Mode::Relay(r) => Some(r),
            Mode::Serverless(_) => None,
        }
    }

    /// Send one game datagram to a peer, directly if we can, else through the relay
    /// (when there is one).
    fn send_game(&self, dst_vip: u8, src_port: u16, dst_port: u16, payload: &[u8]) {
        let me = self.my_vip.load(Ordering::Relaxed);
        if me == 0 {
            return;
        }
        let direct = {
            let mut peers = self.peers.lock().unwrap();
            match peers.get_mut(&dst_vip) {
                Some(p) => {
                    let d = p.direct.filter(|_| p.direct_seen.elapsed() < DIRECT_TIMEOUT);
                    if d.is_none() && self.relay().is_none() && !p.warned && p.last_note.elapsed() > Duration::from_secs(10) {
                        p.warned = true;
                        logf!("no direct path to {} yet (both routers may be strict); still trying", p.name);
                    }
                    d
                }
                None => return,
            }
        };
        match (direct, self.relay()) {
            (Some(addr), _) => {
                let pkt = enc_direct(self.secret.load(Ordering::Relaxed), me, src_port, dst_port, payload);
                self.send_raw(&pkt, addr);
            }
            (None, Some(relay)) => {
                let pkt = enc_data(self.token.load(Ordering::Relaxed), dst_vip, src_port, dst_port, payload);
                self.send_raw(&pkt, relay);
            }
            (None, None) => {}
        }
    }

    fn broadcast_game(&self, src_port: u16, dst_port: u16, payload: &[u8]) {
        let vips: Vec<u8> = self.peers.lock().unwrap().keys().copied().collect();
        for v in vips {
            self.send_game(v, src_port, dst_port, payload);
        }
    }

    /// Hand a datagram from a remote player to the game's socket on `dst_port`.
    fn deliver(&self, src_vip: u8, src_port: u16, dst_port: u16, payload: &[u8]) {
        let mut inj = self.injectors.lock().unwrap();
        let sock = match inj.get(&(src_vip, src_port)) {
            Some(s) => s,
            None => {
                let s = match UdpSocket::bind("127.0.0.1:0") {
                    Ok(s) => s,
                    Err(_) => return,
                };
                if let Ok(SocketAddr::V4(a)) = s.local_addr() {
                    self.inj_by_port.lock().unwrap().insert(a.port(), (src_vip, src_port));
                    if verbose() {
                        logf!("injector 127.0.0.1:{} stands for 10.77.0.{}:{}", a.port(), src_vip, src_port);
                    }
                }
                inj.entry((src_vip, src_port)).or_insert(s)
            }
        };
        let _ = sock.send_to(payload, SocketAddrV4::new(Ipv4Addr::LOCALHOST, dst_port));
    }

    /// Relay mode: the relay sends the full member list.
    fn set_peers(&self, list: Vec<PeerInfo>) {
        let mut peers = self.peers.lock().unwrap();
        let me = self.my_vip.load(Ordering::Relaxed);
        let mut fresh = HashMap::new();
        for p in list {
            if p.vip == me {
                continue;
            }
            let (direct, seen) = match peers.remove(&p.vip) {
                Some(old) if old.public == p.public => (old.direct, old.direct_seen),
                _ => {
                    logf!("player joined: {} = 10.77.0.{} ({})", p.name, p.vip, p.public);
                    (None, Instant::now() - DIRECT_TIMEOUT)
                }
            };
            fresh.insert(
                p.vip,
                Peer { id: 0, name: p.name, public: p.public, lan: p.lan, direct, direct_seen: seen, last_note: Instant::now(), warned: false },
            );
        }
        for (vip, old) in peers.drain() {
            logf!("player left: {} = 10.77.0.{}", old.name, vip);
        }
        *peers = fresh;
    }

    /// Serverless mode: one player's note from the meeting board.
    fn on_note(&self, a: signal::Announce) {
        if a.id == self.peer_id || a.vip == 0 || a.vip == 255 {
            return;
        }
        let mut peers = self.peers.lock().unwrap();
        let me = self.my_vip.load(Ordering::Relaxed);
        if a.vip == me && a.id < self.peer_id {
            // Address clash: the player with the higher id moves.
            let taken: Vec<u8> = peers.keys().copied().chain([a.vip]).collect();
            let mut v = me;
            while taken.contains(&v) {
                v = (signal::random_u64() % 250) as u8 + 1;
            }
            self.my_vip.store(v, Ordering::Relaxed);
            logf!("address 10.77.0.{me} was taken; now 10.77.0.{v}");
        } else if a.vip == me {
            return; // they will move
        }
        // Same player under an old address?
        let stale: Vec<u8> = peers.iter().filter(|(v, p)| p.id == a.id && **v != a.vip).map(|(v, _)| *v).collect();
        for v in stale {
            peers.remove(&v);
        }
        match peers.get_mut(&a.vip) {
            Some(p) if p.id == a.id => {
                p.public = a.public;
                p.lan = a.lan;
                p.name = a.name;
                p.last_note = Instant::now();
            }
            _ => {
                logf!("player found: {} = 10.77.0.{} (public {}, lan {})", a.name, a.vip, a.public, a.lan);
                peers.insert(
                    a.vip,
                    Peer {
                        id: a.id,
                        name: a.name,
                        public: a.public,
                        lan: a.lan,
                        direct: None,
                        direct_seen: Instant::now() - DIRECT_TIMEOUT,
                        last_note: Instant::now(),
                        warned: false,
                    },
                );
            }
        }
    }

    fn expire_peers(&self) {
        let mut peers = self.peers.lock().unwrap();
        peers.retain(|v, p| {
            let alive = p.last_note.elapsed() < PEER_TIMEOUT || p.direct_seen.elapsed() < DIRECT_TIMEOUT;
            if !alive {
                logf!("player left: {} = 10.77.0.{}", p.name, v);
            }
            alive
        });
    }

    fn mark_direct(&self, vip: u8, from: SocketAddrV4) {
        let mut peers = self.peers.lock().unwrap();
        if let Some(p) = peers.get_mut(&vip) {
            if p.direct != Some(from) || p.direct_seen.elapsed() >= DIRECT_TIMEOUT {
                logf!("direct P2P path to {} via {}", p.name, from);
            }
            p.direct = Some(from);
            p.direct_seen = Instant::now();
            p.warned = false;
        }
    }

    fn punch_all(&self) {
        if P2P.load(Ordering::Relaxed) == 0 {
            return;
        }
        let me = self.my_vip.load(Ordering::Relaxed);
        let secret = self.secret.load(Ordering::Relaxed);
        let targets: Vec<(u8, Vec<SocketAddrV4>)> = self
            .peers
            .lock()
            .unwrap()
            .iter()
            .map(|(v, p)| {
                let mut t = Vec::new();
                match p.direct.filter(|_| p.direct_seen.elapsed() < DIRECT_TIMEOUT) {
                    Some(d) => t.push(d),
                    None => {
                        for a in [p.public, p.lan] {
                            if !a.ip().is_unspecified() && a.port() != 0 && !t.contains(&a) {
                                t.push(a);
                            }
                        }
                    }
                }
                (*v, t)
            })
            .collect();
        for (v, addrs) in targets {
            let pkt = enc_punch(PUNCH, secret, me, v);
            for a in addrs {
                self.send_raw(&pkt, a);
            }
        }
    }
}

const DIRECT_TIMEOUT: Duration = Duration::from_secs(6);
const PEER_TIMEOUT: Duration = Duration::from_secs(15);

fn net_thread(n: &'static Net) {
    let mut buf = [0u8; 4096];
    let mut last_tick = Instant::now() - Duration::from_secs(10);
    let mut last_relay_reply = Instant::now();
    let mut joined_logged = false;
    // Serverless bookkeeping
    let stun: Vec<SocketAddrV4> = match n.mode {
        Mode::Serverless(_) => signal::STUN_SERVERS.iter().filter_map(|s| resolve_v4(s)).collect(),
        Mode::Relay(_) => Vec::new(),
    };
    let mut stun_seen: HashMap<SocketAddrV4, SocketAddrV4> = HashMap::new();
    let mut last_stun = Instant::now() - Duration::from_secs(60);
    let mut nat_warned = false;
    loop {
        if let Mode::Serverless(sig) = n.mode {
            for note in sig.take_inbox() {
                if let Some(a) = signal::dec_announce(&note) {
                    n.on_note(a);
                }
            }
        }
        if last_tick.elapsed() >= Duration::from_millis(1000) {
            last_tick = Instant::now();
            match n.mode {
                Mode::Relay(relay) => {
                    let me = n.my_vip.load(Ordering::Relaxed);
                    if me == 0 || last_relay_reply.elapsed() > Duration::from_secs(15) {
                        if me != 0 {
                            log("relay silent for 15s, rejoining");
                            n.my_vip.store(0, Ordering::Relaxed);
                        }
                        n.send_raw(&enc_join(&n.room, &n.name, SocketAddrV4::new(n.lan_ip, local_port(&n.sock))), relay);
                        joined_logged = false;
                    } else {
                        n.send_raw(&enc_keepalive(n.token.load(Ordering::Relaxed)), relay);
                        n.punch_all();
                    }
                }
                Mode::Serverless(sig) => {
                    let have_public = n.public.lock().unwrap().is_some();
                    let every = if have_public { 25 } else { 2 };
                    if last_stun.elapsed() >= Duration::from_secs(every) {
                        last_stun = Instant::now();
                        for s in &stun {
                            n.send_raw(&signal::stun_request(), *s);
                        }
                    }
                    let public = n.public.lock().unwrap().unwrap_or(SocketAddrV4::new(Ipv4Addr::UNSPECIFIED, 0));
                    sig.set_announce(signal::enc_announce(&signal::Announce {
                        id: n.peer_id,
                        vip: n.my_vip.load(Ordering::Relaxed),
                        public,
                        lan: SocketAddrV4::new(n.lan_ip, local_port(&n.sock)),
                        name: n.name.clone(),
                    }));
                    n.expire_peers();
                    let players = n.peers.lock().unwrap().len() + 1;
                    let note = if n.listed {
                        signal::lobby_json(n.peer_id, &n.name, Some(&n.room), players, env!("CARGO_PKG_VERSION"), lanhost::current().as_ref())
                    } else {
                        signal::lobby_json(n.peer_id, "", None, players, env!("CARGO_PKG_VERSION"), None)
                    };
                    sig.set_lobby(Some(note.into_bytes()));
                    n.punch_all();
                }
            }
        }

        let (len, from) = match n.sock.recv_from(&mut buf) {
            Ok((l, SocketAddr::V4(f))) => (l, f),
            _ => continue,
        };
        let pkt = &buf[..len];
        if pkt.is_empty() {
            continue;
        }
        if signal::is_stun_response(pkt) {
            if let Some(mapped) = signal::stun_mapped(pkt) {
                stun_seen.insert(from, mapped);
                let mut cur = n.public.lock().unwrap();
                if *cur != Some(mapped) {
                    logf!("public address (from STUN {from}): {mapped}");
                    *cur = Some(mapped);
                }
                let ports: Vec<u16> = stun_seen.values().map(|a| a.port()).collect();
                if !nat_warned && ports.len() >= 2 && ports.iter().any(|p| *p != ports[0]) {
                    nat_warned = true;
                    log("warning: this router changes ports per destination (symmetric NAT); direct connections may fail with some players");
                }
            }
            continue;
        }
        let secret = n.secret.load(Ordering::Relaxed);
        let from_relay = n.relay() == Some(from);
        if from_relay {
            last_relay_reply = Instant::now();
        }
        match pkt[0] {
            WELCOME if from_relay => {
                if let Some(w) = dec_welcome(pkt) {
                    n.my_vip.store(w.vip, Ordering::Relaxed);
                    n.token.store(w.token, Ordering::Relaxed);
                    n.secret.store(w.secret, Ordering::Relaxed);
                    if !joined_logged {
                        logf!("joined room {} as 10.77.0.{}", n.room, w.vip);
                        joined_logged = true;
                    }
                    n.set_peers(w.peers);
                }
            }
            PEERS if from_relay => {
                if let Some(list) = dec_peers(&pkt[1..]) {
                    n.set_peers(list);
                }
            }
            ERROR if from_relay => {
                let msg = String::from_utf8_lossy(&pkt[1..]).to_string();
                logf!("relay says: {msg}");
                if msg.starts_with("rejoin") {
                    n.my_vip.store(0, Ordering::Relaxed);
                }
            }
            DATA_IN if from_relay => {
                if let Some((src_vip, sp, dp, payload)) = dec_game(&pkt[1..]) {
                    n.deliver(src_vip, sp, dp, payload);
                }
            }
            PUNCH | PUNCH_ACK => {
                if let Some((s, src_vip, dst_vip)) = dec_punch(pkt) {
                    let me = n.my_vip.load(Ordering::Relaxed);
                    if s != secret || dst_vip != me || me == 0 {
                        continue;
                    }
                    if pkt[0] == PUNCH {
                        n.send_raw(&enc_punch(PUNCH_ACK, secret, me, src_vip), from);
                    } else {
                        n.mark_direct(src_vip, from);
                    }
                }
            }
            DIRECT => {
                if pkt.len() > 5 && u32::from_be_bytes([pkt[1], pkt[2], pkt[3], pkt[4]]) == secret {
                    if let Some((src_vip, sp, dp, payload)) = dec_game(&pkt[5..]) {
                        n.mark_direct(src_vip, from);
                        n.deliver(src_vip, sp, dp, payload);
                    }
                }
            }
            _ => {}
        }
    }
}

fn local_port(s: &UdpSocket) -> u16 {
    s.local_addr().map(|a| a.port()).unwrap_or(0)
}

fn sock_port(s: Socket) -> u16 {
    let mut sa = SockAddrIn { family: 0, port: 0, addr: [0; 4], zero: [0; 8] };
    let mut len = std::mem::size_of::<SockAddrIn>() as i32;
    if unsafe { getsockname(s, &mut sa, &mut len) } == 0 {
        u16::from_be(sa.port)
    } else {
        0
    }
}

// ---------------------------------------------------------------- hooks

unsafe extern "system" fn hook_sendto(s: Socket, buf: *const u8, len: i32, flags: i32, to: *const SockAddrIn, tolen: i32) -> i32 {
    let orig: SendToFn = std::mem::transmute(ORIG_SENDTO.load(Ordering::Relaxed));
    if !to.is_null() && tolen >= 16 && (*to).family == AF_INET && len >= 0 {
        let dst = *to;
        let dst_port = u16::from_be(dst.port);
        if verbose() {
            logf!("sendto {}.{}.{}.{}:{} len {} from :{}", dst.addr[0], dst.addr[1], dst.addr[2], dst.addr[3], dst_port, len, sock_port(s));
        }
        if let Some(n) = net() {
            let payload = std::slice::from_raw_parts(buf, len as usize);
            lanhost::on_send(payload);
            if let Some(v) = vip_of(dst.addr) {
                n.send_game(v, sock_port(s), dst_port, payload);
                return len;
            }
            if is_broadcast(dst.addr) {
                n.broadcast_game(sock_port(s), dst_port, payload);
                // fall through: keep real-LAN broadcasts working as well
            }
        }
    }
    orig(s, buf, len, flags, to, tolen)
}

unsafe extern "system" fn hook_recvfrom(s: Socket, buf: *mut u8, len: i32, flags: i32, from: *mut SockAddrIn, fromlen: *mut i32) -> i32 {
    let orig: RecvFromFn = std::mem::transmute(ORIG_RECVFROM.load(Ordering::Relaxed));
    let r = orig(s, buf, len, flags, from, fromlen);
    if r >= 0 && !from.is_null() && !fromlen.is_null() && *fromlen >= 16 && (*from).addr == [127, 0, 0, 1] {
        if let Some(Some(n)) = NET.get() {
            let port = u16::from_be((*from).port);
            if let Some(&(vip, rport)) = n.inj_by_port.lock().unwrap().get(&port) {
                (*from).addr = [VNET[0], VNET[1], VNET[2], vip];
                (*from).port = rport.to_be();
            }
        }
    }
    if verbose() && r > 0 && !from.is_null() {
        let f = *from;
        logf!("recvfrom {}.{}.{}.{}:{} len {} on :{}", f.addr[0], f.addr[1], f.addr[2], f.addr[3], u16::from_be(f.port), r, sock_port(s));
    }
    r
}

unsafe extern "system" fn hook_bind(s: Socket, name: *const SockAddrIn, namelen: i32) -> i32 {
    let orig: BindFn = std::mem::transmute(ORIG_BIND.load(Ordering::Relaxed));
    if !name.is_null() && namelen >= 16 && (*name).family == AF_INET {
        let mut sa = *name;
        logf!("game bind {}.{}.{}.{}:{}", sa.addr[0], sa.addr[1], sa.addr[2], sa.addr[3], u16::from_be(sa.port));
        // Packets from the tunnel arrive on loopback, so the game must listen on all addresses.
        if vip_of(sa.addr).is_some() || (sa.addr != [0, 0, 0, 0] && sa.addr != [127, 0, 0, 1]) {
            sa.addr = [0, 0, 0, 0];
        }
        let r = orig(s, &sa, 16);
        let _ = net(); // start the tunnel as soon as the game opens its network
        return r;
    }
    orig(s, name, namelen)
}

unsafe extern "system" fn hook_gethostbyname(name: *const u8) -> *mut c_void {
    let orig: GetHostByNameFn = std::mem::transmute(ORIG_GETHOSTBYNAME.load(Ordering::Relaxed));
    if verbose() && !name.is_null() {
        let s = std::ffi::CStr::from_ptr(name as *const i8).to_string_lossy();
        logf!("gethostbyname({s})");
    }
    orig(name)
}

unsafe extern "system" fn hook_getadaptersinfo(p: *mut u8, size: *mut u32) -> u32 {
    let orig: GetAdaptersInfoFn = std::mem::transmute(ORIG_GETADAPTERSINFO.load(Ordering::Relaxed));
    let r = orig(p, size);
    if verbose() {
        logf!("GetAdaptersInfo -> {r}");
    }
    // Report our virtual address as the machine's IP, so anything the game puts in its
    // own packets ("connect to me at ...") is an address the tunnel understands.
    if r == 0 && !p.is_null() {
        if let Some(n) = net() {
            let t = Instant::now();
            while n.my_vip.load(Ordering::Relaxed) == 0 && t.elapsed() < Duration::from_secs(3) {
                std::thread::sleep(Duration::from_millis(20));
            }
            let vip = n.my_vip.load(Ordering::Relaxed);
            if vip != 0 {
                let ip = format!("10.77.0.{vip}");
                let mut a = p;
                while !a.is_null() {
                    let addr = a.add(432);
                    let mask = a.add(448);
                    std::ptr::write_bytes(addr, 0, 16);
                    std::ptr::copy_nonoverlapping(ip.as_ptr(), addr, ip.len());
                    std::ptr::write_bytes(mask, 0, 16);
                    std::ptr::copy_nonoverlapping(b"255.255.255.0".as_ptr(), mask, 13);
                    a = *(a as *const *mut u8);
                }
                logf!("reported adapter address {ip} to the game");
            }
        }
    }
    r
}

// ---------------------------------------------------------------- IAT patching

unsafe fn patch_iat(module: *mut u8, target: usize, hook: usize) -> usize {
    if module.is_null() || target == 0 {
        return 0;
    }
    let e_lfanew = *(module.add(0x3c) as *const i32) as usize;
    let opt = module.add(e_lfanew + 24);
    let import_rva = *(opt.add(96 + 8) as *const u32) as usize;
    if import_rva == 0 {
        return 0;
    }
    let mut count = 0;
    let mut desc = module.add(import_rva) as *const u32;
    loop {
        let name_rva = *desc.add(3);
        let first_thunk = *desc.add(4) as usize;
        if name_rva == 0 {
            break;
        }
        let mut slot = module.add(first_thunk) as *mut usize;
        while *slot != 0 {
            if *slot == target {
                let mut old = 0u32;
                VirtualProtect(slot as *mut c_void, 4, 0x04 /*PAGE_READWRITE*/, &mut old);
                *slot = hook;
                VirtualProtect(slot as *mut c_void, 4, old, &mut old);
                count += 1;
            }
            slot = slot.add(1);
        }
        desc = desc.add(5);
    }
    count
}

unsafe fn install_hooks() {
    let ws2 = LoadLibraryA(b"ws2_32.dll\0".as_ptr());
    let iph = LoadLibraryA(b"iphlpapi.dll\0".as_ptr());
    let hooks: [(*mut c_void, &[u8], &AtomicUsize, usize); 5] = [
        (ws2, b"sendto\0", &ORIG_SENDTO, hook_sendto as *const () as usize),
        (ws2, b"recvfrom\0", &ORIG_RECVFROM, hook_recvfrom as *const () as usize),
        (ws2, b"bind\0", &ORIG_BIND, hook_bind as *const () as usize),
        (ws2, b"gethostbyname\0", &ORIG_GETHOSTBYNAME, hook_gethostbyname as *const () as usize),
        (iph, b"GetAdaptersInfo\0", &ORIG_GETADAPTERSINFO, hook_getadaptersinfo as *const () as usize),
    ];
    for (lib, name, orig, _) in hooks.iter() {
        orig.store(GetProcAddress(*lib, name.as_ptr()) as usize, Ordering::Relaxed);
    }
    let net_dll = GetModuleHandleA(b"net.dll\0".as_ptr()) as *mut u8;
    if net_dll.is_null() {
        log("net.dll is not loaded yet; will hook later");
        return;
    }
    NET_HOOKED.store(1, Ordering::Relaxed);
    for (_, name, orig, hook) in hooks {
        let target = orig.load(Ordering::Relaxed);
        let n = patch_iat(net_dll, target, hook);
        logf!("hooked {} in net.dll ({} slot(s))", std::str::from_utf8(&name[..name.len() - 1]).unwrap_or("?"), n);
    }
}

// ---------------------------------------------------------------- entry points

static INSTALLED: AtomicU8 = AtomicU8::new(0);
static NET_HOOKED: AtomicU8 = AtomicU8::new(0);

fn init(module: *mut c_void) {
    if INSTALLED.swap(1, Ordering::SeqCst) != 0 {
        return;
    }
    unsafe {
        DisableThreadLibraryCalls(module);
        // Pin ourselves: Miles may FreeLibrary plugins it doesn't recognise.
        let mut h = std::ptr::null_mut();
        GetModuleHandleExA(0x1 /*PIN*/ | 0x4 /*FROM_ADDRESS*/, init as *const u8, &mut h);
    }
    logf!("m2online {} loaded", env!("CARGO_PKG_VERSION"));
    unsafe { install_hooks() };
    // Only inside the game itself (not the tester).
    let exe = std::env::current_exe().ok().and_then(|p| p.file_name().map(|f| f.to_string_lossy().to_lowercase())).unwrap_or_default();
    if exe.starts_with("majesty") {
        let cfg = load_config();
        log(&menu::install(&game_dir(), &cfg.room, cfg.enabled));
        if cfg.borderless {
            unsafe { display::install(&[b"", b"app.dll\0", b"render.dll\0", b"ui.dll\0", b"rk_theora.dll\0"]) };
        }
        update::start();
    }
}

#[no_mangle]
pub extern "system" fn DllMain(module: *mut c_void, reason: u32, _reserved: *mut c_void) -> i32 {
    if reason == 1 {
        init(module);
    }
    1
}

/// Called once the game is running (from the dinput8 proxy) in case net.dll was not
/// loaded yet when DllMain ran.
fn late_init() {
    if ORIG_SENDTO.load(Ordering::Relaxed) == 0 || unsafe { GetModuleHandleA(b"net.dll\0".as_ptr()) }.is_null() {
        return;
    }
    static LATE: AtomicU8 = AtomicU8::new(0);
    if LATE.swap(1, Ordering::SeqCst) == 0 && NET_HOOKED.load(Ordering::Relaxed) == 0 {
        unsafe { install_hooks() };
    }
}

// ---------------------------------------------------------------- dinput8.dll proxy
//
// Installed as dinput8.dll next to Majesty2.exe, Windows loads us instead of the system
// copy. We forward every export to the real system dinput8.dll.

#[link(name = "kernel32")]
extern "system" {
    fn GetSystemDirectoryA(buf: *mut u8, size: u32) -> u32;
}

static REAL_DINPUT: AtomicUsize = AtomicUsize::new(0);

fn real_proc(name: &[u8]) -> usize {
    unsafe {
        let mut h = REAL_DINPUT.load(Ordering::Relaxed);
        if h == 0 {
            let mut buf = [0u8; 300];
            let n = GetSystemDirectoryA(buf.as_mut_ptr(), 260) as usize;
            let tail = b"\\dinput8.dll\0";
            buf[n..n + tail.len()].copy_from_slice(tail);
            h = LoadLibraryA(buf.as_ptr()) as usize;
            REAL_DINPUT.store(h, Ordering::Relaxed);
            if h == 0 {
                log("could not load the system dinput8.dll");
            }
        }
        if h == 0 { 0 } else { GetProcAddress(h as *mut c_void, name.as_ptr()) as usize }
    }
}

const E_FAIL: i32 = 0x80004005u32 as i32;

#[no_mangle]
pub unsafe extern "system" fn DirectInput8Create(hinst: *mut c_void, ver: u32, riid: *const c_void, out: *mut *mut c_void, outer: *mut c_void) -> i32 {
    late_init();
    let p = real_proc(b"DirectInput8Create\0");
    if p == 0 { return E_FAIL; }
    let f: unsafe extern "system" fn(*mut c_void, u32, *const c_void, *mut *mut c_void, *mut c_void) -> i32 = std::mem::transmute(p);
    f(hinst, ver, riid, out, outer)
}

#[no_mangle]
pub unsafe extern "system" fn DllCanUnloadNow() -> i32 { 1 /* S_FALSE */ }

#[no_mangle]
pub unsafe extern "system" fn DllGetClassObject(clsid: *const c_void, riid: *const c_void, out: *mut *mut c_void) -> i32 {
    let p = real_proc(b"DllGetClassObject\0");
    if p == 0 { return E_FAIL; }
    let f: unsafe extern "system" fn(*const c_void, *const c_void, *mut *mut c_void) -> i32 = std::mem::transmute(p);
    f(clsid, riid, out)
}

#[no_mangle]
pub unsafe extern "system" fn DllRegisterServer() -> i32 { E_FAIL }
#[no_mangle]
pub unsafe extern "system" fn DllUnregisterServer() -> i32 { E_FAIL }

#[no_mangle]
pub unsafe extern "system" fn GetdfDIJoystick() -> *const c_void {
    let p = real_proc(b"GetdfDIJoystick\0");
    if p == 0 { return std::ptr::null(); }
    let f: unsafe extern "system" fn() -> *const c_void = std::mem::transmute(p);
    f()
}

// Test entry points: let m2online/tester drive the hooks without the game.
#[no_mangle]
pub unsafe extern "system" fn m2o_sendto(s: Socket, buf: *const u8, len: i32, flags: i32, to: *const SockAddrIn, tolen: i32) -> i32 { hook_sendto(s, buf, len, flags, to, tolen) }
#[no_mangle]
pub unsafe extern "system" fn m2o_recvfrom(s: Socket, buf: *mut u8, len: i32, flags: i32, from: *mut SockAddrIn, fromlen: *mut i32) -> i32 { hook_recvfrom(s, buf, len, flags, from, fromlen) }
#[no_mangle]
pub unsafe extern "system" fn m2o_bind(s: Socket, name: *const SockAddrIn, namelen: i32) -> i32 { hook_bind(s, name, namelen) }