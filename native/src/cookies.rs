//! claude.ai session cookies from the Claude Desktop profiles: ~/.config/Claude
//! and ~/.claude_spaces/<slug>. Each is a Chromium profile whose cookies are
//! encrypted with a key kept in KWallet.

use crate::config::home;
use aes::cipher::{block_padding::Pkcs7, BlockDecryptMut, KeyIvInit};
use hmac::{Hmac, Mac};
use sha2::Digest;
use std::path::PathBuf;

fn profile_dirs() -> Vec<PathBuf> {
    let mut dirs = vec![];
    let default = home().join(".config/Claude");
    if default.is_dir() {
        dirs.push(default);
    }
    if let Ok(rd) = std::fs::read_dir(home().join(".claude_spaces")) {
        let mut spaces: Vec<_> = rd.flatten().map(|e| e.path()).filter(|p| p.is_dir()).collect();
        spaces.sort();
        dirs.extend(spaces);
    }
    dirs
}

fn wallet_password() -> Option<Vec<u8>> {
    let out = std::process::Command::new("kwallet-query")
        .args(["-r", "Claude Safe Storage", "-f", "Claude Keys", "kdewallet"])
        .output()
        .ok()?;
    let pw = String::from_utf8_lossy(&out.stdout).trim().to_string();
    (out.status.success() && !pw.is_empty() && !pw.contains("does not exist")).then(|| pw.into_bytes())
}

/// PBKDF2-HMAC-SHA1 with one iteration is a single HMAC block.
fn derive_key(password: &[u8]) -> [u8; 16] {
    let mut mac = Hmac::<sha1::Sha1>::new_from_slice(password).unwrap();
    mac.update(b"saltysalt\x00\x00\x00\x01");
    let mut key = [0u8; 16];
    key.copy_from_slice(&mac.finalize().into_bytes()[..16]);
    key
}

fn decrypt(value: &[u8], host: &str, key: &[u8; 16]) -> Option<String> {
    if !(value.starts_with(b"v10") || value.starts_with(b"v11")) {
        return None;
    }
    let raw = cbc::Decryptor::<aes::Aes128>::new(key.into(), &[b' '; 16].into())
        .decrypt_padded_vec_mut::<Pkcs7>(&value[3..])
        .ok()?;
    // Chromium 130+ prefixes the plaintext with sha256(host_key).
    let digest = sha2::Sha256::digest(host.as_bytes());
    let raw = raw.strip_prefix(digest.as_slice()).unwrap_or(&raw);
    String::from_utf8(raw.to_vec()).ok()
}

/// (profile name, sessionKey) for every logged-in desktop profile.
pub fn session_keys() -> Vec<(String, String)> {
    let dirs = profile_dirs();
    if dirs.is_empty() {
        return vec![];
    }
    let Some(pw) = wallet_password() else { return vec![] };
    let key = derive_key(&pw);
    let tmp = crate::config::xdg("XDG_RUNTIME_DIR", ".cache").join("claude-usage-tray-cookies.db");
    let mut found = vec![];
    for profile in dirs {
        let db = profile.join("Cookies");
        // Read a copy: Chromium keeps the live database locked.
        if !db.exists() || std::fs::copy(&db, &tmp).is_err() {
            continue;
        }
        let rows: Vec<(String, Vec<u8>)> = rusqlite::Connection::open(&tmp)
            .and_then(|c| {
                let mut st = c.prepare(
                    "SELECT host_key, encrypted_value FROM cookies \
                     WHERE name = 'sessionKey' AND host_key LIKE '%claude.ai'",
                )?;
                let rows = st.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?.flatten().collect();
                Ok(rows)
            })
            .unwrap_or_default();
        let _ = std::fs::remove_file(&tmp);
        let name = profile.file_name().unwrap().to_string_lossy().into_owned();
        if let Some(cookie) = rows
            .iter()
            .filter_map(|(h, v)| decrypt(v, h, &key))
            .find(|c| c.starts_with("sk-ant-"))
        {
            found.push((name, cookie));
        }
    }
    found
}
