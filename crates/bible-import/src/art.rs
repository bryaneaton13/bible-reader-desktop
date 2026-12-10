//! Imports `verse-art.jsonl` (from versescapes `export_reader_art.py`) into `art.db`.

use std::io::{BufRead, BufReader};
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::{Context as _, Result, bail};
use bible_store::art::{ArtWriter, DEFAULT_CDN_BASE, NewDesign, NewVariant};
use serde::Deserialize;

#[derive(Deserialize)]
struct ExportDesign {
    id: i64,
    book: u8,
    chapter: u16,
    v_start: u16,
    v_end: u16,
    color: u32,
    #[serde(default)]
    blur: String,
    #[serde(default)]
    attribution: String,
    #[serde(default)]
    rank: i32,
    variants: Vec<ExportVariant>,
}

#[derive(Deserialize)]
struct ExportVariant {
    width: u32,
    height: u32,
    token: String,
}

pub fn import(jsonl_path: &Path, out_path: &Path) -> Result<(usize, usize)> {
    let file = std::fs::File::open(jsonl_path)
        .with_context(|| format!("opening {}", jsonl_path.display()))?;
    let reader = BufReader::new(file);

    let generated_at = iso_now_utc();
    let source = jsonl_path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("verse-art.jsonl");
    let mut writer = ArtWriter::create(out_path, &generated_at, source, DEFAULT_CDN_BASE)?;

    let mut designs = 0usize;
    let mut variants = 0usize;
    for (line_no, line) in reader.lines().enumerate() {
        let line = line?;
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let rec: ExportDesign = serde_json::from_str(trimmed)
            .with_context(|| format!("parsing {}:{}", jsonl_path.display(), line_no + 1))?;
        if rec.variants.is_empty() {
            continue;
        }
        let Some(book) = bible_core::book_by_num(rec.book) else {
            bail!(
                "invalid book number {} at {}:{}",
                rec.book,
                jsonl_path.display(),
                line_no + 1
            );
        };
        if rec.chapter == 0 || rec.chapter > book.chapters || rec.v_start == 0 {
            continue;
        }
        let blur = if rec.blur.is_empty() {
            Vec::new()
        } else {
            decode_b64(&rec.blur).with_context(|| {
                format!("decoding blur at {}:{}", jsonl_path.display(), line_no + 1)
            })?
        };
        let v_list: Vec<NewVariant> = rec
            .variants
            .into_iter()
            .map(|v| NewVariant {
                width: v.width,
                height: v.height,
                token: v.token,
            })
            .collect();
        variants += v_list.len();
        writer.add_design(&NewDesign {
            id: rec.id,
            book: rec.book,
            chapter: rec.chapter,
            v_start: rec.v_start,
            v_end: rec.v_end.max(rec.v_start),
            color: rec.color,
            blur,
            attribution: if rec.attribution.is_empty() {
                "© YouVersion".into()
            } else {
                rec.attribution
            },
            rank: rec.rank,
            variants: v_list,
        })?;
        designs += 1;
    }
    writer.finish()?;
    println!(
        "art: {designs} designs, {variants} variants -> {}",
        out_path.display()
    );
    Ok((designs, variants))
}

fn decode_b64(input: &str) -> Result<Vec<u8>> {
    let s = input.trim().trim_end_matches('=');
    let mut vals = Vec::with_capacity(s.len());
    for b in s.bytes() {
        let v = match b {
            b'A'..=b'Z' => b - b'A',
            b'a'..=b'z' => b - b'a' + 26,
            b'0'..=b'9' => b - b'0' + 52,
            b'+' | b'-' => 62,
            b'/' | b'_' => 63,
            _ => bail!("invalid base64 byte: {b}"),
        };
        vals.push(v);
    }
    if vals.len() % 4 == 1 {
        bail!("invalid base64 length");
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

fn iso_now_utc() -> String {
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    // Howard Hinnant civil-from-days algorithm, zero extra deps.
    let z = (secs / 86_400) as i64 + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = y + i64::from(m <= 2);
    let rem = secs % 86_400;
    let hh = rem / 3600;
    let mm = (rem % 3600) / 60;
    let ss = rem % 60;
    format!("{year:04}-{m:02}-{d:02}T{hh:02}:{mm:02}:{ss:02}Z")
}

#[cfg(test)]
mod tests {
    use super::*;
    use bible_core::ChapterRef;
    use bible_store::ArtStore;

    #[test]
    fn imports_synthetic_jsonl_into_art_db() {
        let dir =
            std::env::temp_dir().join(format!("bible-import-art-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let jsonl = dir.join("verse-art.jsonl");
        let db = dir.join("art.db");

        // Synthetic test fixture only.
        let sample = concat!(
            r#"{"id":101,"book":19,"chapter":34,"v_start":14,"v_end":14,"color":3368601,"blur":"AAAA","attribution":"© Synthetic","rank":0,"variants":[{"width":1280,"height":1280,"token":"eyJhbGciOiJFUzI1NiJ9.c3F1YXJl.c2lnMQ"},{"width":1080,"height":1920,"token":"eyJhbGciOiJFUzI1NiJ9.cG9ydHJhaXQ.c2lnMg"}]}"#,
            "\n"
        );
        std::fs::write(&jsonl, sample).unwrap();

        let (designs, variants) = import(&jsonl, &db).unwrap();
        assert_eq!(designs, 1);
        assert_eq!(variants, 2);

        let store = ArtStore::open(&db).unwrap();
        let idx = store.load_index().unwrap();
        assert_eq!(idx.chapter_count(ChapterRef::new(19, 34)), 1);
        assert!(
            store
                .variant_url(101, 1280, 1280, Some("thumb"))
                .unwrap()
                .unwrap()
                .ends_with("/1280x1280.jpg?size=thumb")
        );
        std::fs::remove_dir_all(&dir).ok();
    }
}
