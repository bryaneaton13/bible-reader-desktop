//! Read-only verse-art index (`art.db`) and writer for `bible-import`.
//!
//! Schema follows `docs/08-verse-art.md` §4.3:
//!   meta(key TEXT PRIMARY KEY, value TEXT)
//!   designs(id, book, chapter, v_start, v_end, color, blur, attribution, rank)
//!   variants(design_id, width, height, token)
//!
//! No YouVersion data lives in this repo; `art.db` is built locally from the
//! owner's export and loaded at runtime from the personal data directory.

use std::collections::HashMap;
use std::path::Path;

use crate::companion::DailyPassage;
use anyhow::{Context as _, Result, anyhow, bail};
use bible_core::{ChapterRef, VerseSet};
use rusqlite::{Connection, OpenFlags, OptionalExtension, params};

pub const ART_SCHEMA_VERSION: &str = "1";
pub const DEFAULT_CDN_BASE: &str = "https://cdn.youversion.com/images/base";

const SCHEMA: &str = "
CREATE TABLE meta(key TEXT PRIMARY KEY, value TEXT NOT NULL);
CREATE TABLE designs(
    id INTEGER PRIMARY KEY,
    book INTEGER NOT NULL,
    chapter INTEGER NOT NULL,
    v_start INTEGER NOT NULL,
    v_end INTEGER NOT NULL,
    color INTEGER NOT NULL,
    blur BLOB NOT NULL,
    attribution TEXT NOT NULL,
    rank INTEGER NOT NULL
);
CREATE TABLE variants(
    design_id INTEGER NOT NULL,
    width INTEGER NOT NULL,
    height INTEGER NOT NULL,
    token BLOB NOT NULL,
    PRIMARY KEY (design_id, width, height)
);
CREATE INDEX designs_chapter ON designs(book, chapter);
";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ArtMeta {
    pub schema_version: String,
    pub generated_at: String,
    pub source: String,
    pub design_count: usize,
    pub cdn_base: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct VariantSize {
    pub width: u32,
    pub height: u32,
}

impl VariantSize {
    pub fn is_square(self) -> bool {
        self.width == self.height
    }

    pub fn is_portrait(self) -> bool {
        self.height > self.width
    }

    pub fn aspect_ratio(self) -> f32 {
        if self.height == 0 {
            1.0
        } else {
            self.width as f32 / self.height as f32
        }
    }

    pub fn chip_label(self) -> &'static str {
        if self.is_square() {
            "□ Square"
        } else if self.is_portrait() {
            "▯ Portrait"
        } else {
            "▭ Landscape"
        }
    }
}

/// Design metadata kept in memory at launch (no CDN tokens in memory).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DesignMeta {
    pub id: i64,
    pub book: u8,
    pub chapter: u16,
    pub v_start: u16,
    pub v_end: u16,
    /// Average RGB color (`0xRRGGBB`).
    pub color: u32,
    /// Optional 3×3 RGB blur preview (27 bytes).
    pub blur: Vec<u8>,
    pub attribution: String,
    pub rank: i32,
    pub variants: Vec<VariantSize>,
}

impl DesignMeta {
    pub fn chapter_ref(&self) -> ChapterRef {
        ChapterRef::new(self.book, self.chapter)
    }

    /// Preferred variant for panel thumbnails: square if present, else smallest portrait/variant.
    pub fn preferred_thumb(&self) -> Option<VariantSize> {
        self.variants.iter().copied().min_by_key(|v| {
            (
                if v.is_square() { 0 } else { 1 },
                v.width * v.height,
                v.width,
            )
        })
    }

    /// Preferred variant for full view: largest portrait if present, else largest variant.
    pub fn preferred_full(&self) -> Option<VariantSize> {
        self.variants.iter().copied().max_by_key(|v| {
            (
                if v.is_portrait() { 1 } else { 0 },
                v.width * v.height,
                v.width,
            )
        })
    }

    pub fn covers_verse(&self, verse: u16) -> bool {
        self.v_start <= verse && verse <= self.v_end
    }
}

/// One design row written into `art.db`.
#[derive(Debug, Clone)]
pub struct NewDesign {
    pub id: i64,
    pub book: u8,
    pub chapter: u16,
    pub v_start: u16,
    pub v_end: u16,
    pub color: u32,
    pub blur: Vec<u8>,
    pub attribution: String,
    pub rank: i32,
    pub variants: Vec<NewVariant>,
}

#[derive(Debug, Clone)]
pub struct NewVariant {
    pub width: u32,
    pub height: u32,
    /// Raw JWT token string (`header.payload.signature`).
    pub token: String,
}

/// In-memory chapter lookup table loaded from `art.db` at launch with zero network.
#[derive(Debug, Default, Clone)]
pub struct ArtIndex {
    chapters: HashMap<ChapterRef, Vec<DesignMeta>>,
    design_count: usize,
    variant_count: usize,
}

impl ArtIndex {
    pub fn is_empty(&self) -> bool {
        self.design_count == 0
    }

    pub fn design_count(&self) -> usize {
        self.design_count
    }

    pub fn variant_count(&self) -> usize {
        self.variant_count
    }

    pub fn chapter_count(&self, chapter: ChapterRef) -> usize {
        self.chapters.get(&chapter).map_or(0, Vec::len)
    }

    pub fn chapter_has_art(&self, chapter: ChapterRef) -> bool {
        self.chapter_count(chapter) > 0
    }

    pub fn chapter_designs(&self, chapter: ChapterRef) -> &[DesignMeta] {
        self.chapters.get(&chapter).map_or(&[], Vec::as_slice)
    }

    /// Designs matching `passage` exactly (same book, chapter, `v_start`, and `v_end`).
    pub fn exact_passage_designs(&self, passage: DailyPassage) -> Vec<&DesignMeta> {
        self.chapter_designs(passage.chapter_ref())
            .iter()
            .filter(|d| d.v_start == passage.v_start && d.v_end == passage.v_end)
            .collect()
    }

    /// All verses in `chapter` covered by at least one design.
    pub fn verses_with_art(&self, chapter: ChapterRef) -> VerseSet {
        VerseSet::new(
            self.chapter_designs(chapter)
                .iter()
                .flat_map(|d| d.v_start..=d.v_end),
        )
    }
}

/// Writes a new `art.db`. Used only by `bible-import`.
pub struct ArtWriter {
    conn: Connection,
    design_count: usize,
    generated_at: String,
    source: String,
    cdn_base: String,
}

impl ArtWriter {
    pub fn create(path: &Path, generated_at: &str, source: &str, cdn_base: &str) -> Result<Self> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)
                .with_context(|| format!("creating {}", parent.display()))?;
        }
        if path.exists() {
            std::fs::remove_file(path).with_context(|| format!("removing {}", path.display()))?;
        }
        let conn = Connection::open(path)?;
        conn.execute_batch("PRAGMA journal_mode = OFF; PRAGMA synchronous = OFF;")?;
        conn.execute_batch(SCHEMA)?;
        conn.execute_batch("BEGIN")?;
        Ok(Self {
            conn,
            design_count: 0,
            generated_at: generated_at.to_string(),
            source: source.to_string(),
            cdn_base: cdn_base.trim_end_matches('/').to_string(),
        })
    }

    pub fn add_design(&mut self, design: &NewDesign) -> Result<()> {
        self.conn.execute(
            "INSERT INTO designs(id, book, chapter, v_start, v_end, color, blur, attribution, rank)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
            params![
                design.id,
                design.book,
                design.chapter,
                design.v_start,
                design.v_end,
                design.color,
                &design.blur,
                &design.attribution,
                design.rank,
            ],
        )?;
        for v in &design.variants {
            let blob = encode_jwt_token(&v.token)?;
            self.conn.execute(
                "INSERT INTO variants(design_id, width, height, token) VALUES (?1, ?2, ?3, ?4)",
                params![design.id, v.width, v.height, blob],
            )?;
        }
        self.design_count += 1;
        Ok(())
    }

    pub fn finish(self) -> Result<()> {
        for (k, v) in [
            ("schema_version", ART_SCHEMA_VERSION.to_string()),
            ("generated_at", self.generated_at),
            ("source", self.source),
            ("design_count", self.design_count.to_string()),
            ("cdn_base", self.cdn_base),
        ] {
            self.conn
                .execute("INSERT INTO meta VALUES (?1, ?2)", params![k, v])?;
        }
        self.conn.execute_batch("COMMIT; VACUUM;")?;
        Ok(())
    }
}

/// Read-only handle to `art.db`.
pub struct ArtStore {
    conn: Connection,
    pub meta: ArtMeta,
}

impl ArtStore {
    pub fn open(path: &Path) -> Result<Self> {
        let conn = Connection::open_with_flags(
            path,
            OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
        )
        .with_context(|| format!("opening {}", path.display()))?;
        let get = |key: &str| -> Result<String> {
            conn.query_row("SELECT value FROM meta WHERE key = ?1", [key], |r| r.get(0))
                .with_context(|| format!("missing art.db meta key {key}"))
        };
        let meta = ArtMeta {
            schema_version: get("schema_version")?,
            generated_at: get("generated_at")?,
            source: get("source")?,
            design_count: get("design_count")?.parse().unwrap_or(0),
            cdn_base: get("cdn_base")?,
        };
        Ok(Self { conn, meta })
    }

    /// Load all designs and their variant dimensions into an in-memory chapter map.
    pub fn load_index(&self) -> Result<ArtIndex> {
        let mut variants_by_design: HashMap<i64, Vec<VariantSize>> = HashMap::new();
        let mut v_stmt = self.conn.prepare(
            "SELECT design_id, width, height FROM variants ORDER BY design_id, width, height",
        )?;
        let mut variant_count = 0usize;
        let v_rows = v_stmt.query_map([], |r| {
            Ok((
                r.get::<_, i64>(0)?,
                VariantSize {
                    width: r.get(1)?,
                    height: r.get(2)?,
                },
            ))
        })?;
        for row in v_rows {
            let (did, size) = row?;
            variants_by_design.entry(did).or_default().push(size);
            variant_count += 1;
        }

        let mut stmt = self.conn.prepare(
            "SELECT id, book, chapter, v_start, v_end, color, blur, attribution, rank
             FROM designs
             ORDER BY book, chapter, v_start, v_end, rank, id",
        )?;
        let rows = stmt.query_map([], |r| {
            let id: i64 = r.get(0)?;
            Ok(DesignMeta {
                id,
                book: r.get(1)?,
                chapter: r.get(2)?,
                v_start: r.get(3)?,
                v_end: r.get(4)?,
                color: r.get(5)?,
                blur: r.get(6)?,
                attribution: r.get(7)?,
                rank: r.get(8)?,
                variants: Vec::new(),
            })
        })?;

        let mut chapters: HashMap<ChapterRef, Vec<DesignMeta>> = HashMap::new();
        let mut design_count = 0usize;
        for row in rows {
            let mut d = row?;
            d.variants = variants_by_design.remove(&d.id).unwrap_or_default();
            if d.variants.is_empty() {
                continue;
            }
            let ch = d.chapter_ref();
            chapters.entry(ch).or_default().push(d);
            design_count += 1;
        }

        Ok(ArtIndex {
            chapters,
            design_count,
            variant_count,
        })
    }

    /// Look up one variant's CDN token and build its URL (e.g. `size = Some("thumb")`).
    pub fn variant_url(
        &self,
        design_id: i64,
        width: u32,
        height: u32,
        size: Option<&str>,
    ) -> Result<Option<String>> {
        let blob: Option<Vec<u8>> = self
            .conn
            .query_row(
                "SELECT token FROM variants WHERE design_id = ?1 AND width = ?2 AND height = ?3",
                params![design_id, width, height],
                |r| r.get(0),
            )
            .optional()?;
        let Some(blob) = blob else {
            return Ok(None);
        };
        let jwt = decode_jwt_token(&blob)?;
        let mut url = format!("{}/{jwt}/{width}x{height}.jpg", self.meta.cdn_base);
        if let Some(s) = size {
            url.push_str("?size=");
            url.push_str(s);
        }
        Ok(Some(url))
    }
}

/// Pack a 3-part base64url JWT into length-prefixed decoded bytes (saves ~25% over raw ASCII).
pub fn encode_jwt_token(jwt: &str) -> Result<Vec<u8>> {
    let mut parts = jwt.split('.');
    let p1 = parts.next().ok_or_else(|| anyhow!("missing JWT part 1"))?;
    let p2 = parts.next().ok_or_else(|| anyhow!("missing JWT part 2"))?;
    let p3 = parts.next().ok_or_else(|| anyhow!("missing JWT part 3"))?;
    if parts.next().is_some() {
        bail!("unexpected extra JWT segment");
    }
    let mut out = Vec::with_capacity(jwt.len() * 3 / 4 + 6);
    for p in [p1, p2, p3] {
        let raw = b64url_decode(p)?;
        let len: u16 = raw
            .len()
            .try_into()
            .map_err(|_| anyhow!("JWT segment too long"))?;
        out.extend_from_slice(&len.to_le_bytes());
        out.extend_from_slice(&raw);
    }
    Ok(out)
}

/// Reconstruct the 3-part base64url JWT from its compact binary representation.
pub fn decode_jwt_token(blob: &[u8]) -> Result<String> {
    let mut pos = 0usize;
    let mut parts = Vec::with_capacity(3);
    for _ in 0..3 {
        if pos + 2 > blob.len() {
            bail!("truncated token blob");
        }
        let len = u16::from_le_bytes([blob[pos], blob[pos + 1]]) as usize;
        pos += 2;
        if pos + len > blob.len() {
            bail!("truncated token segment");
        }
        parts.push(b64url_encode(&blob[pos..pos + len]));
        pos += len;
    }
    if pos != blob.len() {
        bail!("trailing bytes in token blob");
    }
    Ok(parts.join("."))
}

const B64URL_ALPHABET: &[u8; 64] =
    b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";

fn b64url_encode(input: &[u8]) -> String {
    let mut out = String::with_capacity((input.len() * 4).div_ceil(3));
    let (chunks, rem) = input.as_chunks::<3>();
    for chunk in chunks {
        let n = ((chunk[0] as u32) << 16) | ((chunk[1] as u32) << 8) | (chunk[2] as u32);
        out.push(B64URL_ALPHABET[((n >> 18) & 63) as usize] as char);
        out.push(B64URL_ALPHABET[((n >> 12) & 63) as usize] as char);
        out.push(B64URL_ALPHABET[((n >> 6) & 63) as usize] as char);
        out.push(B64URL_ALPHABET[(n & 63) as usize] as char);
    }
    if rem.len() == 1 {
        let n = (rem[0] as u32) << 16;
        out.push(B64URL_ALPHABET[((n >> 18) & 63) as usize] as char);
        out.push(B64URL_ALPHABET[((n >> 12) & 63) as usize] as char);
    } else if rem.len() == 2 {
        let n = ((rem[0] as u32) << 16) | ((rem[1] as u32) << 8);
        out.push(B64URL_ALPHABET[((n >> 18) & 63) as usize] as char);
        out.push(B64URL_ALPHABET[((n >> 12) & 63) as usize] as char);
        out.push(B64URL_ALPHABET[((n >> 6) & 63) as usize] as char);
    }
    out
}

fn b64url_decode(input: &str) -> Result<Vec<u8>> {
    let s = input.trim_end_matches('=');
    let mut vals = Vec::with_capacity(s.len());
    for b in s.bytes() {
        let v = match b {
            b'A'..=b'Z' => b - b'A',
            b'a'..=b'z' => b - b'a' + 26,
            b'0'..=b'9' => b - b'0' + 52,
            b'-' | b'+' => 62,
            b'_' | b'/' => 63,
            _ => bail!("invalid base64url byte: {b}"),
        };
        vals.push(v);
    }
    if vals.len() % 4 == 1 {
        bail!("invalid base64url length");
    }
    let mut out = Vec::with_capacity(vals.len() * 3 / 4);
    for chunk in vals.chunks(4) {
        let a = chunk[0] as u32;
        let b = chunk[1] as u32;
        out.push(((a << 2) | (b >> 4)) as u8);
        if chunk.len() >= 3 {
            let c = chunk[2] as u32;
            out.push((((b & 0x0f) << 4) | (c >> 2)) as u8);
            if chunk.len() == 4 {
                let d = chunk[3] as u32;
                out.push((((c & 0x03) << 6) | d) as u8);
            }
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn jwt_token_round_trips_compactly() {
        // Synthetic JWT-shaped token (not a real YouVersion token).
        let jwt =
            "eyJhbGciOiJFUzI1NiJ9.eyJwYXNzYWdlIjoiUFNBLjM0LjE0In0.dGVzdF9zaWduYXR1cmVfYnl0ZXM";
        let blob = encode_jwt_token(jwt).unwrap();
        assert!(blob.len() < jwt.len());
        assert_eq!(decode_jwt_token(&blob).unwrap(), jwt);
    }

    #[test]
    fn write_and_read_art_db() {
        let dir = std::env::temp_dir().join(format!("bible-store-art-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("art.db");

        let mut writer =
            ArtWriter::create(&path, "2026-12-09T00:00:00Z", "synthetic", DEFAULT_CDN_BASE)
                .unwrap();
        let jwt_sq = "eyJhbGciOiJFUzI1NiJ9.c3F1YXJl.c2lnMQ";
        let jwt_pt = "eyJhbGciOiJFUzI1NiJ9.cG9ydHJhaXQ.c2lnMg";
        writer
            .add_design(&NewDesign {
                id: 42,
                book: 19,
                chapter: 34,
                v_start: 14,
                v_end: 14,
                color: 0x336699,
                blur: vec![120; 27],
                attribution: "© Synthetic".into(),
                rank: 0,
                variants: vec![
                    NewVariant {
                        width: 1280,
                        height: 1280,
                        token: jwt_sq.into(),
                    },
                    NewVariant {
                        width: 1080,
                        height: 1920,
                        token: jwt_pt.into(),
                    },
                ],
            })
            .unwrap();
        writer.finish().unwrap();

        let store = ArtStore::open(&path).unwrap();
        assert_eq!(store.meta.design_count, 1);
        let idx = store.load_index().unwrap();
        let ch = ChapterRef::new(19, 34);
        assert!(idx.chapter_has_art(ch));
        assert_eq!(idx.chapter_count(ch), 1);
        assert!(idx.verses_with_art(ch).contains(14));
        assert!(!idx.verses_with_art(ch).contains(15));

        let d = &idx.chapter_designs(ch)[0];
        assert_eq!(
            d.preferred_thumb(),
            Some(VariantSize {
                width: 1280,
                height: 1280
            })
        );
        assert_eq!(
            d.preferred_full(),
            Some(VariantSize {
                width: 1080,
                height: 1920
            })
        );

        let thumb_url = store
            .variant_url(42, 1280, 1280, Some("thumb"))
            .unwrap()
            .unwrap();
        assert_eq!(
            thumb_url,
            format!("{DEFAULT_CDN_BASE}/{jwt_sq}/1280x1280.jpg?size=thumb")
        );
        let orig_url = store.variant_url(42, 1080, 1920, None).unwrap().unwrap();
        assert_eq!(
            orig_url,
            format!("{DEFAULT_CDN_BASE}/{jwt_pt}/1080x1920.jpg")
        );

        // Exact passage matching distinguishes single verse vs range.
        assert_eq!(
            idx.exact_passage_designs(DailyPassage::new(19, 34, 14, 14))
                .len(),
            1
        );
        assert!(
            idx.exact_passage_designs(DailyPassage::new(19, 34, 14, 15))
                .is_empty()
        );
        assert!(
            idx.exact_passage_designs(DailyPassage::new(19, 34, 15, 15))
                .is_empty()
        );
        std::fs::remove_dir_all(&dir).ok();
    }
}
