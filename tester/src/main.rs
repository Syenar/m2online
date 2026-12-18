//! Drives m2online.dll's hooks like the game would, to test the tunnel end to end.
//!   tester <dll> host <game_port>        - binds, broadcasts "HELLO", answers "JOIN?" with "WELCOME"
//!   tester <dll> join <game_port> <bcast_port> - binds, waits for HELLO broadcast, replies, expects WELCOME
use std::ffi::c_void;
use std::time::{Duration, Instant};

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct SockAddrIn { family: u16, port: u16, addr: [u8; 4], zero: [u8; 8] }

#[link(name = "kernel32")]
extern "system" {
    fn LoadLibraryA(n: *const u8) -> *mut c_void;
    fn GetProcAddress(h: *mut c_void, n: *const u8) -> *mut c_void;
}
#[link(name = "ws2_32")]
extern "system" {
    fn WSAStartup(v: u16, d: *mut u8) -> i32;
    fn socket(af: i32, ty: i32, proto: i32) -> usize;
    fn setsockopt(s: usize, level: i32, opt: i32, val: *const u8, len: i32) -> i32;
    fn ioctlsocket(s: usize, cmd: i32, arg: *mut u32) -> i32;
}
type SendTo = unsafe extern "system" fn(usize, *const u8, i32, i32, *const SockAddrIn, i32) -> i32;
type RecvFrom = unsafe extern "system" fn(usize, *mut u8, i32, i32, *mut SockAddrIn, *mut i32) -> i32;
type Bind = unsafe extern "system" fn(usize, *const SockAddrIn, i32) -> i32;

fn sa(ip: [u8; 4], port: u16) -> SockAddrIn { SockAddrIn { family: 2, port: port.to_be(), addr: ip, zero: [0; 8] } }

fn main() {
    let a: Vec<String> = std::env::args().collect();
    let dll = format!("{}\0", a[1]);
    let mode = a[2].clone();
    let port: u16 = a[3].parse().unwrap();
    unsafe {
        let mut d = [0u8; 512];
        WSAStartup(0x202, d.as_mut_ptr());
        let h = LoadLibraryA(dll.as_ptr());
        assert!(!h.is_null(), "load dll");
        let sendto: SendTo = std::mem::transmute(GetProcAddress(h, b"m2o_sendto\0".as_ptr()));
        let recvfrom: RecvFrom = std::mem::transmute(GetProcAddress(h, b"m2o_recvfrom\0".as_ptr()));
        let bind: Bind = std::mem::transmute(GetProcAddress(h, b"m2o_bind\0".as_ptr()));
        let s = socket(2, 2, 17);
        let one = 1u32.to_le_bytes();
        setsockopt(s, 0xffff, 0x20, one.as_ptr(), 4); // SO_BROADCAST
        let mut nb = 1u32;
        ioctlsocket(s, 0x8004667eu32 as i32, &mut nb); // FIONBIO
        assert_eq!(bind(s, &sa([0, 0, 0, 0], port), 16), 0, "bind");
        let start = Instant::now();
        let mut last = Instant::now() - Duration::from_secs(5);
        let mut buf = [0u8; 1500];
        let secs: u64 = std::env::var("M2ONLINE_TEST_SECS").ok().and_then(|v| v.parse().ok()).unwrap_or(40);
        while start.elapsed() < Duration::from_secs(secs) {
            if mode == "host" && last.elapsed() > Duration::from_secs(1) {
                last = Instant::now();
                let m = b"HELLO from host";
                sendto(s, m.as_ptr(), m.len() as i32, 0, &sa([255, 255, 255, 255], a.get(4).map(|p| p.parse().unwrap()).unwrap_or(port)), 16);
            }
            let mut from = SockAddrIn::default();
            let mut fl = 16i32;
            let r = recvfrom(s, buf.as_mut_ptr(), buf.len() as i32, 0, &mut from, &mut fl);
            if r > 0 && from.addr[..2] != [10, 77] {
                continue; // ignore the real-LAN copy; we're testing the tunnel
            }
            if r > 0 {
                let msg = String::from_utf8_lossy(&buf[..r as usize]).to_string();
                let f = from;
                println!("[{mode}] got '{msg}' from {}.{}.{}.{}:{}", f.addr[0], f.addr[1], f.addr[2], f.addr[3], u16::from_be(f.port));
                let reply: &[u8] = if msg.starts_with("HELLO") { b"JOIN? please" } else if msg.starts_with("JOIN?") { b"WELCOME to the kingdom" } else { b"" };
                if !reply.is_empty() {
                    sendto(s, reply.as_ptr(), reply.len() as i32, 0, &f, 16);
                }
                if msg.starts_with("WELCOME") {
                    println!("[{mode}] SUCCESS: full round trip over the tunnel");
                    return;
                }
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        println!("[{mode}] timed out");
    }
}
