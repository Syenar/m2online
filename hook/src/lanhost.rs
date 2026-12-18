//! Notices when the game hosts a LAN game, for the server browser's "hosting" badge.
//!
//! Majesty 2's LAN packets start with a 34-byte header (0x07, then zeros), a u16, a u8
//! length and that many bytes of "ip:port" text, then a u32 body length and the body.
//! A browsing game broadcasts 5-byte bodies (queries). A game that creates a server
//! broadcasts its server info, whose body holds a "{GUID}" string followed by the
//! server name, password, mission, max players and version.

use std::sync::Mutex;
use std::time::{Duration, Instant};

#[derive(Clone, Debug, PartialEq)]
pub struct HostInfo {
    pub name: String,
    pub mission: String,
    pub max_players: u32,
    pub players: u32,
    pub password: bool,
}

pub enum Packet {
    Query,
    ServerInfo(HostInfo),
}

/// How long a game counts as hosting after it last sent its server info. The game only
/// sends it when the server is created and when someone browsing asks.
pub const HOSTING_TTL: Duration = Duration::from_secs(600);

fn body(p: &[u8]) -> Option<&[u8]> {
    if p.len() < 37 || p[0] != 7 || p[1..34].iter().any(|&b| b != 0) {
        return None;
    }
    let addr_len = p[36] as usize;
    let at = 37 + addr_len;
    let len = u32::from_le_bytes(p.get(at..at + 4)?.try_into().ok()?) as usize;
    p.get(at + 4..at + 4 + len)
}

fn pstr(b: &[u8], at: &mut usize) -> Option<String> {
    let n = *b.get(*at)? as usize;
    let s = b.get(*at + 1..*at + 1 + n)?;
    *at += 1 + n;
    Some(String::from_utf8_lossy(s).into_owned())
}

pub fn parse(p: &[u8]) -> Option<Packet> {
    let b = body(p)?;
    if b.len() == 5 {
        return Some(Packet::Query);
    }
    // The GUID string: a length byte of 38 followed by '{'.
    let g = (0..b.len().min(24).saturating_sub(1)).find(|&i| b[i] == 38 && b[i + 1] == b'{')?;
    let mut at = g;
    let guid = pstr(b, &mut at)?;
    if !guid.ends_with('}') {
        return None;
    }
    let name = pstr(b, &mut at)?;
    let password = !pstr(b, &mut at)?.is_empty();
    let mission = pstr(b, &mut at)?;
    let max_players = u32::from_le_bytes(b.get(at..at + 4)?.try_into().ok()?);
    let players = u32::from_le_bytes(b.get(b.len() - 4..)?.try_into().ok()?);
    if max_players == 0 || max_players > 16 || players > max_players {
        return None;
    }
    Some(Packet::ServerInfo(HostInfo { name, mission, max_players, players, password }))
}

static HOSTING: Mutex<Option<(HostInfo, Instant)>> = Mutex::new(None);

/// Look at a packet the game is sending.
pub fn on_send(p: &[u8]) {
    match parse(p) {
        Some(Packet::ServerInfo(h)) => *HOSTING.lock().unwrap() = Some((h, Instant::now())),
        // Browsing again means the game left its server.
        Some(Packet::Query) => *HOSTING.lock().unwrap() = None,
        None => {}
    }
}

pub fn current() -> Option<HostInfo> {
    let mut g = HOSTING.lock().unwrap();
    if g.as_ref().is_some_and(|(_, t)| t.elapsed() > HOSTING_TTL) {
        *g = None;
    }
    g.as_ref().map(|(h, _)| h.clone())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn unhex(s: &str) -> Vec<u8> {
        (0..s.len()).step_by(2).map(|i| u8::from_str_radix(&s[i..i + 2], 16).unwrap()).collect()
    }

    // Captured from Majesty 2 1.5.356 ex1 (server "badgetest", 1 vs 1 map mp_01).
    const HEAD: &str = "070000000000000000000000000000000000000000000000000000000000000000008a056531302e37372e302e3135333a333231302031302e37372e302e3135333a333231302031302e37372e302e3135333a333231302031302e37372e302e3135333a333231302031302e37372e302e3135333a333231302031302e37372e302e3135333a33323130";
    const INFO: &str = "76000000000100060270267b36373942313534322d313630412d343732362d413335432d4641344244413842344233327d0962616467657465737400206d756c7469706c617965725f6d697373696f6e732f6d705f30313a6d705f3031020000000b312e352e3335362065783100000000000000000001000000";
    const QUERY: &str = "050000000100000500";

    #[test]
    fn server_info() {
        match parse(&unhex(&(HEAD.to_string() + INFO))) {
            Some(Packet::ServerInfo(h)) => assert_eq!(
                h,
                HostInfo {
                    name: "badgetest".into(),
                    mission: "multiplayer_missions/mp_01:mp_01".into(),
                    max_players: 2,
                    players: 1,
                    password: false
                }
            ),
            _ => panic!("not parsed"),
        }
    }

    #[test]
    fn query_and_junk() {
        assert!(matches!(parse(&unhex(&(HEAD.to_string() + QUERY))), Some(Packet::Query)));
        assert!(parse(b"hello").is_none());
        let mut p = unhex(&(HEAD.to_string() + INFO));
        p.truncate(p.len() - 30);
        assert!(parse(&p).is_none());
    }

    #[test]
    fn hosting_state() {
        on_send(&unhex(&(HEAD.to_string() + INFO)));
        assert_eq!(current().unwrap().name, "badgetest");
        on_send(&unhex(&(HEAD.to_string() + QUERY)));
        assert!(current().is_none());
    }
}
