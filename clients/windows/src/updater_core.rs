//! OS-neutral updater logic: FIPS 180-4 SHA-256 verification and
//! `voxis.cli update` JSON parsing for Windows MSI releases.
//! Note: Windows builds ship `perMachine` MSI installers (`MajorUpgrade`), so
//! unprivileged in-process folder swaps and in-place downgrade rollbacks are
//! not supported on Windows.

use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};

use serde_json::Value;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CheckStatus {
    Available {
        version: String,
        tag: String,
        asset_name: String,
        sha256: String,
        size: u64,
        publisher: Option<String>,
        notes_url: String,
    },
    UpToDate,
    NoKey(String),
    NoBuild(String),
    Error(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DownloadedAsset {
    pub version: String,
    pub path: PathBuf,
    pub sha256: String,
    pub size: u64,
    pub publisher: Option<String>,
}

pub fn parse_check_json(text: &str) -> Result<CheckStatus, String> {
    let v: Value = serde_json::from_str(text).map_err(|e| format!("invalid update check JSON: {e}"))?;
    let status = v.get("status").and_then(Value::as_str).unwrap_or("");
    match status {
        "available" => {
            let asset = v.get("asset").ok_or("missing asset in update check output")?;
            Ok(CheckStatus::Available {
                version: v.get("version").and_then(Value::as_str).unwrap_or("").into(),
                tag: v.get("tag").and_then(Value::as_str).unwrap_or("").into(),
                asset_name: asset.get("name").and_then(Value::as_str).unwrap_or("").into(),
                sha256: asset.get("sha256").and_then(Value::as_str).unwrap_or("").into(),
                size: asset.get("size").and_then(Value::as_u64).unwrap_or(0),
                publisher: asset.get("publisher").and_then(Value::as_str).map(str::to_string),
                notes_url: v.get("notes_url").and_then(Value::as_str).unwrap_or("").into(),
            })
        }
        "up_to_date" => Ok(CheckStatus::UpToDate),
        "no_key" => Ok(CheckStatus::NoKey(
            v.get("message").and_then(Value::as_str).unwrap_or("no key").into(),
        )),
        "no_build" => Ok(CheckStatus::NoBuild(
            v.get("message").and_then(Value::as_str).unwrap_or("no build").into(),
        )),
        "error" => Ok(CheckStatus::Error(
            v.get("error").and_then(Value::as_str).unwrap_or("update error").into(),
        )),
        other => Err(format!("unknown update check status {other:?}")),
    }
}

pub fn parse_download_json(text: &str) -> Result<DownloadedAsset, String> {
    let v: Value = serde_json::from_str(text).map_err(|e| format!("invalid update download JSON: {e}"))?;
    let status = v.get("status").and_then(Value::as_str).unwrap_or("");
    if status == "error" {
        return Err(v
            .get("error")
            .and_then(Value::as_str)
            .unwrap_or("update download failed")
            .to_string());
    }
    if status != "downloaded" {
        return Err(format!("unexpected update download status {status:?}"));
    }
    let asset = v.get("asset").ok_or("missing asset in download output")?;
    let path = v
        .get("path")
        .and_then(Value::as_str)
        .map(PathBuf::from)
        .ok_or("missing path in download output")?;
    Ok(DownloadedAsset {
        version: v.get("version").and_then(Value::as_str).unwrap_or("").into(),
        path,
        sha256: asset.get("sha256").and_then(Value::as_str).unwrap_or("").into(),
        size: asset.get("size").and_then(Value::as_u64).unwrap_or(0),
        publisher: asset.get("publisher").and_then(Value::as_str).map(str::to_string),
    })
}

/// Standard FIPS 180-4 SHA-256 digest as lowercase 64-char hex.
pub fn sha256_hex(data: &[u8]) -> String {
    let mut h = Sha256::new();
    h.update(data);
    h.finalize_hex()
}

pub fn verify_file_sha256(path: &Path, expected_hex: &str, expected_size: Option<u64>) -> Result<(), String> {
    let mut file = fs::File::open(path).map_err(|e| format!("updater: open downloaded file: {e}"))?;
    let mut hasher = Sha256::new();
    let mut buf = [0u8; 65536];
    let mut total = 0u64;
    loop {
        let n = file.read(&mut buf).map_err(|e| format!("updater: read file: {e}"))?;
        if n == 0 {
            break;
        }
        total += n as u64;
        hasher.update(&buf[..n]);
    }
    if let Some(sz) = expected_size
        && total != sz
    {
        return Err(format!("updater: size mismatch (expected {sz}, got {total})"));
    }
    let got = hasher.finalize_hex();
    if !got.eq_ignore_ascii_case(expected_hex) {
        return Err(format!(
            "updater: SHA-256 mismatch (expected {expected_hex}, got {got})"
        ));
    }
    Ok(())
}

struct Sha256 {
    state: [u32; 8],
    len_bits: u64,
    buf: [u8; 64],
    buf_len: usize,
}

impl Sha256 {
    fn new() -> Self {
        Sha256 {
            state: [
                0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab, 0x5be0cd19,
            ],
            len_bits: 0,
            buf: [0; 64],
            buf_len: 0,
        }
    }

    fn update(&mut self, mut data: &[u8]) {
        self.len_bits = self.len_bits.wrapping_add((data.len() as u64) * 8);
        if self.buf_len > 0 {
            let take = (64 - self.buf_len).min(data.len());
            self.buf[self.buf_len..self.buf_len + take].copy_from_slice(&data[..take]);
            self.buf_len += take;
            data = &data[take..];
            if self.buf_len == 64 {
                let block = self.buf;
                self.compress(&block);
                self.buf_len = 0;
            }
        }
        while data.len() >= 64 {
            let block: [u8; 64] = data[..64].try_into().unwrap();
            self.compress(&block);
            data = &data[64..];
        }
        if !data.is_empty() {
            self.buf[..data.len()].copy_from_slice(data);
            self.buf_len = data.len();
        }
    }

    fn compress(&mut self, block: &[u8; 64]) {
        const K: [u32; 64] = [
            0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4, 0xab1c5ed5, 0xd807aa98,
            0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe, 0x9bdc06a7, 0xc19bf174, 0xe49b69c1, 0xefbe4786,
            0x0fc19dc6, 0x240ca1cc, 0x2de92c6f, 0x4a7484aa, 0x5cb0a9dc, 0x76f988da, 0x983e5152, 0xa831c66d, 0xb00327c8,
            0xbf597fc7, 0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967, 0x27b70a85, 0x2e1b2138, 0x4d2c6dfc, 0x53380d13,
            0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85, 0xa2bfe8a1, 0xa81a664b, 0xc24b8b70, 0xc76c51a3, 0xd192e819,
            0xd6990624, 0xf40e3585, 0x106aa070, 0x19a4c116, 0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a,
            0x5b9cca4f, 0x682e6ff3, 0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7,
            0xc67178f2,
        ];
        let mut w = [0u32; 64];
        for (i, chunk) in block.chunks_exact(4).enumerate() {
            w[i] = u32::from_be_bytes(chunk.try_into().unwrap());
        }
        for i in 16..64 {
            let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16].wrapping_add(s0).wrapping_add(w[i - 7]).wrapping_add(s1);
        }
        let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut h] = self.state;
        for i in 0..64 {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ ((!e) & g);
            let temp1 = h
                .wrapping_add(s1)
                .wrapping_add(ch)
                .wrapping_add(K[i])
                .wrapping_add(w[i]);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let temp2 = s0.wrapping_add(maj);
            h = g;
            g = f;
            f = e;
            e = d.wrapping_add(temp1);
            d = c;
            c = b;
            b = a;
            a = temp1.wrapping_add(temp2);
        }
        self.state[0] = self.state[0].wrapping_add(a);
        self.state[1] = self.state[1].wrapping_add(b);
        self.state[2] = self.state[2].wrapping_add(c);
        self.state[3] = self.state[3].wrapping_add(d);
        self.state[4] = self.state[4].wrapping_add(e);
        self.state[5] = self.state[5].wrapping_add(f);
        self.state[6] = self.state[6].wrapping_add(g);
        self.state[7] = self.state[7].wrapping_add(h);
    }

    fn finalize_hex(mut self) -> String {
        let bit_len = self.len_bits;
        self.buf[self.buf_len] = 0x80;
        self.buf_len += 1;
        if self.buf_len > 56 {
            self.buf[self.buf_len..64].fill(0);
            let block = self.buf;
            self.compress(&block);
            self.buf_len = 0;
        }
        self.buf[self.buf_len..56].fill(0);
        self.buf[56..64].copy_from_slice(&bit_len.to_be_bytes());
        let block = self.buf;
        self.compress(&block);
        let mut out = String::with_capacity(64);
        for word in self.state {
            out.push_str(&format!("{word:08x}"));
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sha256_matches_nist_vectors() {
        assert_eq!(
            sha256_hex(b"abc"),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        assert_eq!(
            sha256_hex(b""),
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
    }

    #[test]
    fn verify_file_sha256_enforces_exact_size_and_digest() {
        let dir = std::env::temp_dir().join(format!("voxis-updater-sha-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let file = dir.join("Voxis-0.4.0-x64.msi");
        fs::write(&file, b"abc").unwrap();

        let digest = sha256_hex(b"abc");
        assert!(verify_file_sha256(&file, &digest, Some(3)).is_ok());
        assert!(
            verify_file_sha256(&file, &digest, Some(4))
                .unwrap_err()
                .contains("size mismatch")
        );
        assert!(
            verify_file_sha256(&file, &"0".repeat(64), Some(3))
                .unwrap_err()
                .contains("SHA-256 mismatch")
        );
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn parses_cli_check_and_download_json() {
        let check_raw = r#"{"status":"available","version":"0.4.0","tag":"v0.4.0","notes_url":"https://github.com/x/y","asset":{"name":"Voxis-0.4.0-x64.msi","sha256":"0123","size":1234,"publisher":"Voxis"}}"#;
        match parse_check_json(check_raw).unwrap() {
            CheckStatus::Available {
                version,
                size,
                publisher,
                ..
            } => {
                assert_eq!(version, "0.4.0");
                assert_eq!(size, 1234);
                assert_eq!(publisher.as_deref(), Some("Voxis"));
            }
            other => panic!("unexpected {other:?}"),
        }
        let dl_raw = r#"{"status":"downloaded","version":"0.4.0","path":"C:\\tmp\\Voxis.msi","asset":{"name":"Voxis.msi","sha256":"abcd","size":999,"publisher":null}}"#;
        let dl = parse_download_json(dl_raw).unwrap();
        assert_eq!(dl.version, "0.4.0");
        assert_eq!(dl.size, 999);
        assert_eq!(dl.publisher, None);
    }
}
