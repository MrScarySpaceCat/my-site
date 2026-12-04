use std::collections::HashMap;
use std::io::Write;
use std::path::Path;

use bytes::Bytes;
use serde_json::{Map, Value};

pub struct Asset {
    pub content_type: String,
    pub raw: Bytes,
    /// Pre-compressed at startup; `None` when brotli wouldn't shrink it.
    pub br: Option<Bytes>,
}

pub struct StaticAssets {
    by_path: HashMap<String, Asset>,
    versions: Value,
}

impl StaticAssets {
    pub fn get(&self, path: &str) -> Option<&Asset> {
        self.by_path.get(path)
    }

    pub fn versions(&self) -> Value {
        self.versions.clone()
    }
}

/// Load every file under `root` into memory: raw + brotli-compressed bytes,
/// content type, and a content hash for cache-busting (`file stem` -> hash).
pub fn load(root: &Path) -> StaticAssets {
    let mut by_path = HashMap::new();
    let mut versions = Map::new();
    let mut stack = vec![root.to_path_buf()];

    while let Some(dir) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                stack.push(path);
                continue;
            }
            let Ok(rel) = path.strip_prefix(root) else {
                continue;
            };
            let rel = rel.to_string_lossy().replace('\\', "/");
            let Ok(raw) = std::fs::read(&path) else {
                continue;
            };

            let stem = path
                .file_stem()
                .map(|s| s.to_string_lossy().replace('-', "_"))
                .unwrap_or_else(|| rel.clone());
            versions.insert(stem, Value::String(format!("{:08x}", fnv1a64(&raw))));

            let compressed = brotli_encode(&raw, 9);
            let br = (compressed.len() < raw.len()).then(|| Bytes::from(compressed));

            by_path.insert(
                rel,
                Asset {
                    content_type: mime_guess::from_path(&path)
                        .first_or_octet_stream()
                        .to_string(),
                    raw: Bytes::from(raw),
                    br,
                },
            );
        }
    }

    StaticAssets {
        by_path,
        versions: Value::Object(versions),
    }
}

pub fn brotli_encode(data: &[u8], quality: u32) -> Vec<u8> {
    let mut out = Vec::new();
    {
        let mut writer = brotli::CompressorWriter::new(&mut out, 4096, quality, 22);
        writer
            .write_all(data)
            .expect("brotli write to Vec cannot fail");
    }
    out
}

/// FNV-1a: deterministic across restarts (unlike std's randomized hasher),
/// which matters for stable cache-busting query strings.
fn fnv1a64(bytes: &[u8]) -> u64 {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for byte in bytes {
        hash ^= *byte as u64;
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    hash
}
