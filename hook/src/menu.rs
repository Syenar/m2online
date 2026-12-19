//! Puts online play into the game's own Multiplayer menu.
//!
//! Majesty 2's Internet button leads to GameSpy, which is gone. At start-up we read the
//! game's own menu_multiplayer.xml out of its resource pak, point that button at the LAN
//! screen (which the mod carries over the internet), label it "Online: ROOM", and write the
//! result to resource.mod, the folder the game reads loose override files from. No game
//! file is shipped with the mod; the menu is always derived from the installed game.

use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};

const ENTRY: &str = "interface/enGUIne/Skins/General/Windows/menu_multiplayer.xml";
/// Our files start with this, so we only ever replace or remove our own.
const MARK: &str = "<!-- m2online: generated, safe to delete -->";

fn override_path(game: &Path) -> PathBuf {
    game.join("resource.mod").join(ENTRY.replace('/', "\\"))
}

/// Read one file out of a zip archive (the game's .pak files are zips).
pub fn read_zip_entry(zip: &[u8], name: &str) -> Option<Vec<u8>> {
    let eocd = (0..zip.len().saturating_sub(21)).rev().take(70_000).find(|&i| zip[i..i + 4] == [0x50, 0x4b, 5, 6])?;
    let u16at = |o: usize| u16::from_le_bytes([zip[o], zip[o + 1]]) as usize;
    let u32at = |o: usize| u32::from_le_bytes(zip[o..o + 4].try_into().unwrap()) as usize;
    let count = u16at(eocd + 10);
    let mut p = u32at(eocd + 16);
    for _ in 0..count {
        if zip.get(p..p + 46)?[..4] != [0x50, 0x4b, 1, 2] {
            return None;
        }
        let (method, csize, nlen, xlen, clen, local) =
            (u16at(p + 10), u32at(p + 20), u16at(p + 28), u16at(p + 30), u16at(p + 32), u32at(p + 42));
        let n = zip.get(p + 46..p + 46 + nlen)?;
        if n.eq_ignore_ascii_case(name.as_bytes()) {
            zip.get(local..local + 30)?;
            let data = local + 30 + u16at(local + 26) + u16at(local + 28);
            let raw = zip.get(data..data + csize)?;
            return match method {
                0 => Some(raw.to_vec()),
                8 => miniz_oxide::inflate::decompress_to_vec(raw).ok(),
                _ => None,
            };
        }
        p += 46 + nlen + xlen + clen;
    }
    None
}

fn xml_escape(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;")
}

/// Turn the game's multiplayer menu into one whose Internet button plays online.
pub fn patch(xml: &str, room: &str) -> Option<String> {
    let start = xml.find("<s_name>but_INET</s_name>")?;
    let end = start + xml[start..].find("</ButtonWithText>")?;
    let room = xml_escape(room);
    let block = xml[start..end]
        .replacen("<s_text>#uiINET</s_text>", &format!("<s_text>Online: {room}</s_text>"), 1)
        .replacen(
            "<s_hint>#uiINET_hint</s_hint>",
            &format!("<s_hint>Play over the internet with m2online in room {room}. Change the room with M2OnlineSetup or the server browser.</s_hint>"),
            1,
        )
        .replacen("StartGameSpyAction", "StartLANAction", 1);
    if !block.contains("StartLANAction") || !block.contains("Online: ") {
        return None;
    }
    let body = format!("{}{}{}", &xml[..start], block, &xml[end..]);
    // Keep the XML declaration first.
    Some(match body.find("?>") {
        Some(i) if body.starts_with("<?xml") => format!("{}\r\n{MARK}{}", &body[..i + 2], &body[i + 2..]),
        _ => format!("{MARK}\r\n{body}"),
    })
}

fn ours_or_absent(p: &Path) -> bool {
    match fs::File::open(p) {
        Ok(mut f) => {
            let mut head = vec![0u8; 256];
            let n = f.read(&mut head).unwrap_or(0);
            String::from_utf8_lossy(&head[..n]).contains(MARK)
        }
        Err(_) => true,
    }
}

/// Write (or with `enabled == false`, remove) our menu override. Returns what happened.
pub fn install(game: &Path, room: &str, enabled: bool) -> String {
    let out = override_path(game);
    if !ours_or_absent(&out) {
        return "menu: resource.mod already has another menu_multiplayer.xml; left it alone".into();
    }
    if !enabled {
        let _ = fs::remove_file(&out);
        return "menu: online button removed (disabled)".into();
    }
    let paks = ["resource\\resource_patch.pak", "resource\\resource.pak"];
    let Some(xml) = paks.iter().find_map(|p| fs::read(game.join(p)).ok().and_then(|z| read_zip_entry(&z, ENTRY))) else {
        return "menu: multiplayer menu not found in the game's paks".into();
    };
    let Some(new) = patch(&String::from_utf8_lossy(&xml), room) else {
        return "menu: multiplayer menu has an unexpected layout; left it alone".into();
    };
    if fs::read(&out).map(|o| o == new.as_bytes()).unwrap_or(false) {
        return format!("menu: Online button ready (room {room})");
    }
    if let Some(d) = out.parent() {
        let _ = fs::create_dir_all(d);
    }
    match fs::write(&out, new) {
        Ok(()) => format!("menu: Online button added (room {room})"),
        Err(e) => format!("menu: could not write {}: {e}", out.display()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const XML: &str = "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\r\n<Root><ButtonWithText><s_name>but_LAN</s_name><s_text>#uiLAN</s_text><events><s_MT_MOUSELCLICK>StartLANAction</s_MT_MOUSELCLICK></events></ButtonWithText>\
<ButtonWithText><s_name>but_INET</s_name><s_hint>#uiINET_hint</s_hint><s_text>#uiINET</s_text><events><s_MT_MOUSELCLICK>StartGameSpyAction</s_MT_MOUSELCLICK></events></ButtonWithText></Root>";

    #[test]
    fn patches_only_the_internet_button() {
        let p = patch(XML, "A&B").unwrap();
        assert!(p.starts_with("<?xml version=\"1.0\" encoding=\"UTF-8\"?>\r\n<!-- m2online"));
        assert!(p.contains("<s_text>#uiLAN</s_text>"));
        assert!(p.contains("<s_text>Online: A&amp;B</s_text>"));
        assert!(!p.contains("StartGameSpyAction"));
        assert_eq!(p.matches("StartLANAction").count(), 2);
        assert!(patch("<Root/>", "X").is_none());
    }

    #[test]
    fn reads_deflated_and_stored_zip_entries() {
        // A tiny zip with "a.txt" stored and "b/c.xml" deflated, built by Python's zipfile.
        let zip: &[u8] = include_bytes!("../testdata/tiny.zip");
        assert_eq!(read_zip_entry(zip, "a.txt").unwrap(), b"hello");
        assert_eq!(read_zip_entry(zip, "B/C.XML").unwrap(), b"<x>deflated deflated deflated</x>");
        assert!(read_zip_entry(zip, "missing").is_none());
    }

    #[test]
    fn real_game_menu() {
        // Runs only on a PC with Majesty 2 installed in the usual Steam folder.
        let game = Path::new(r"D:\SteamLibrary\steamapps\common\Majesty 2 Collection");
        let Ok(z) = fs::read(game.join(r"resource\resource_patch.pak")) else { return };
        let xml = read_zip_entry(&z, ENTRY).unwrap();
        let p = patch(&String::from_utf8_lossy(&xml), "PUBLIC").unwrap();
        assert!(p.contains("<s_text>Online: PUBLIC</s_text>"));
    }
}
