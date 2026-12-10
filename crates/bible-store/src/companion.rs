//! Personal reading companion index: videos, Verse of the Day calendar, and
//! trending signals loaded from local JSON files outside the repo.
//!
//! No YouVersion data lives in this repository. When no personal files exist,
//! `CompanionIndex::default()` is empty and the app behaves identically to a
//! standard public build.

use std::collections::{HashMap, HashSet};
use std::fmt;
use std::path::Path;

use bible_core::{BOOKS, ChapterRef, VerseId};
use serde::Deserialize;

/// One Verse-of-the-Day passage (a single verse or a same-chapter verse range).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct DailyPassage {
    pub book: u8,
    pub chapter: u16,
    pub v_start: u16,
    pub v_end: u16,
}

impl DailyPassage {
    pub fn new(book: u8, chapter: u16, v_start: u16, v_end: u16) -> Self {
        Self {
            book,
            chapter,
            v_start,
            v_end: v_end.max(v_start),
        }
    }

    pub fn single(verse: VerseId) -> Self {
        Self::new(verse.book(), verse.chapter(), verse.verse(), verse.verse())
    }

    pub fn chapter_ref(self) -> ChapterRef {
        ChapterRef::new(self.book, self.chapter)
    }

    pub fn start_verse(self) -> VerseId {
        VerseId::new(self.book, self.chapter, self.v_start)
    }

    pub fn end_verse(self) -> VerseId {
        VerseId::new(self.book, self.chapter, self.v_end)
    }

    pub fn is_range(self) -> bool {
        self.v_end > self.v_start
    }

    pub fn verses(self) -> impl Iterator<Item = VerseId> {
        let book = self.book;
        let chapter = self.chapter;
        (self.v_start..=self.v_end).map(move |v| VerseId::new(book, chapter, v))
    }

    /// Human-readable reference: `"John 3:16"` or `"Isaiah 43:18–19"`.
    pub fn label(self) -> String {
        if self.v_end > self.v_start {
            format!("{}–{}", self.start_verse(), self.v_end)
        } else {
            self.start_verse().to_string()
        }
    }

    /// Parse a single-chapter USFM passage id (`"JHN.3.16"`, `"ISA.43.18-19"`,
    /// or `"ISA.43.18-ISA.43.19"`). Cross-chapter ranges and chapter-only ids return `None`.
    pub fn parse_usfm(pid: &str) -> Option<Self> {
        let trimmed = pid.trim().to_uppercase();
        let (left, right_opt) = match trimmed.split_once('-') {
            Some((a, b)) => (a, Some(b)),
            None => (trimmed.as_str(), None),
        };
        let mut parts = left.split('.');
        let code = parts.next()?;
        let book = bible_core::book_by_code(code)?;
        let ch: u16 = parts.next()?.parse().ok()?;
        let v_start: u16 = parts.next()?.parse().ok()?;
        if parts.next().is_some() || ch == 0 || ch > book.chapters || v_start == 0 {
            return None;
        }
        let v_end = match right_opt {
            None => v_start,
            Some(right) => {
                if let Ok(v) = right.parse::<u16>() {
                    v
                } else {
                    let mut rparts = right.split('.');
                    let rcode = rparts.next()?;
                    let rbook = bible_core::book_by_code(rcode)?;
                    let rch: u16 = rparts.next()?.parse().ok()?;
                    let rv: u16 = rparts.next()?.parse().ok()?;
                    if rparts.next().is_some() || rbook.num != book.num || rch != ch {
                        return None;
                    }
                    rv
                }
            }
        };
        if v_end < v_start {
            return None;
        }
        Some(Self::new(book.num, ch, v_start, v_end))
    }
}

impl fmt::Display for DailyPassage {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.label())
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VideoEntry {
    pub bible_com_id: u64,
    pub title: String,
    pub runtime_secs: u32,
    pub orientation: String,
    pub playlists: Vec<String>,
    pub chapter_count: usize,
}

impl VideoEntry {
    pub fn watch_url(&self) -> String {
        format!("https://www.bible.com/en/videos/{}", self.bible_com_id)
    }

    pub fn formatted_runtime(&self) -> String {
        let m = self.runtime_secs / 60;
        let s = self.runtime_secs % 60;
        format!("{m}:{s:02}")
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ChapterVideos {
    /// Videos primarily about this chapter (or narrow section containing it).
    pub primary: Vec<VideoEntry>,
    /// Theme / broader videos that mention this chapter among others.
    pub also_mentions: Vec<VideoEntry>,
    /// Book-level overview videos tagged only to the book.
    pub book_overviews: Vec<VideoEntry>,
}

impl ChapterVideos {
    pub fn chapter_count(&self) -> usize {
        self.primary.len() + self.also_mentions.len()
    }

    pub fn is_empty(&self) -> bool {
        self.primary.is_empty() && self.also_mentions.is_empty() && self.book_overviews.is_empty()
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VotdFlag {
    pub day: u16,
    pub date_label: String,
    pub passage_id: String,
    pub has_art: bool,
}

impl VotdFlag {
    pub fn label(&self) -> String {
        format!("Verse of the day on {}", self.date_label)
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ChapterFlags {
    pub votd: Vec<VotdFlag>,
    pub trending: Vec<String>,
}

impl ChapterFlags {
    pub fn is_empty(&self) -> bool {
        self.votd.is_empty() && self.trending.is_empty()
    }

    pub fn is_trending(&self) -> bool {
        !self.trending.is_empty()
    }
}

/// Loaded companion metadata (videos + VOTD + trending). All parts are optional.
#[derive(Debug, Clone, Default)]
pub struct CompanionIndex {
    has_videos: bool,
    has_flags: bool,
    videos: HashMap<u64, VideoEntry>,
    chapter_primary: HashMap<ChapterRef, Vec<u64>>,
    chapter_also: HashMap<ChapterRef, Vec<u64>>,
    book_overviews: HashMap<u8, Vec<u64>>,
    votd: HashMap<ChapterRef, Vec<VotdFlag>>,
    votd_by_day: HashMap<u16, DailyPassage>,
    trending: HashMap<ChapterRef, Vec<String>>,
}

impl CompanionIndex {
    /// Load optional `videos.json`, `votd.json` (or `votd-*.json`), and
    /// `trending.json` from `dir`. Missing files are silently skipped.
    pub fn load_dir(dir: &Path) -> Self {
        let mut idx = Self::default();
        if !dir.is_dir() {
            return idx;
        }
        let videos_path = dir.join("videos.json");
        if let Ok(raw) = std::fs::read_to_string(&videos_path) {
            let _ = idx.load_videos_json(&raw);
        }
        if let Some(votd_path) = find_votd_file(dir)
            && let Ok(raw) = std::fs::read_to_string(&votd_path)
        {
            let _ = idx.load_votd_json(&raw);
        }
        if let Some(trending_path) = find_trending_file(dir)
            && let Ok(raw) = std::fs::read_to_string(&trending_path)
        {
            let _ = idx.load_trending_json(&raw);
        }
        idx
    }

    pub fn has_videos(&self) -> bool {
        self.has_videos
    }

    pub fn has_votd(&self) -> bool {
        !self.votd_by_day.is_empty()
    }

    /// Look up the Verse of the Day for 1-based `day_of_year` (`1..=366`).
    /// On leap day 366, falls back to day 365 if the calendar has only 365 days.
    pub fn votd_for_day(&self, day_of_year: u16) -> Option<DailyPassage> {
        if day_of_year == 0 || day_of_year > 366 {
            return None;
        }
        self.votd_by_day.get(&day_of_year).copied().or_else(|| {
            (day_of_year == 366)
                .then(|| self.votd_by_day.get(&365).copied())
                .flatten()
        })
    }

    pub fn has_any(&self) -> bool {
        self.has_videos || self.has_flags
    }

    pub fn video_count(&self) -> usize {
        self.videos.len()
    }

    pub fn chapter_video_count(&self, chapter: ChapterRef) -> usize {
        self.chapter_primary.get(&chapter).map_or(0, Vec::len)
            + self.chapter_also.get(&chapter).map_or(0, Vec::len)
    }

    pub fn videos_for(&self, chapter: ChapterRef) -> ChapterVideos {
        let lookup = |ids: Option<&Vec<u64>>| -> Vec<VideoEntry> {
            ids.into_iter()
                .flatten()
                .filter_map(|id| self.videos.get(id).cloned())
                .collect()
        };
        let primary = lookup(self.chapter_primary.get(&chapter));
        let also_mentions = lookup(self.chapter_also.get(&chapter));
        let seen: HashSet<u64> = primary
            .iter()
            .chain(also_mentions.iter())
            .map(|v| v.bible_com_id)
            .collect();
        let book_overviews = lookup(self.book_overviews.get(&chapter.book))
            .into_iter()
            .filter(|v| !seen.contains(&v.bible_com_id))
            .collect();
        ChapterVideos {
            primary,
            also_mentions,
            book_overviews,
        }
    }

    pub fn flags_for(&self, chapter: ChapterRef) -> ChapterFlags {
        ChapterFlags {
            votd: self.votd.get(&chapter).cloned().unwrap_or_default(),
            trending: self.trending.get(&chapter).cloned().unwrap_or_default(),
        }
    }

    pub fn load_videos_json(&mut self, json: &str) -> anyhow::Result<()> {
        let doc: VideosFile = serde_json::from_str(json)?;
        let mut playlists_by_vid: HashMap<u64, Vec<String>> = HashMap::new();
        for pl in doc.playlists {
            let title = pl.title.trim().to_string();
            if title.is_empty() {
                continue;
            }
            for item in pl.videos {
                if let Some(id) = item.bible_com_id {
                    let entry = playlists_by_vid.entry(id).or_default();
                    if !entry.contains(&title) {
                        entry.push(title.clone());
                    }
                }
            }
        }

        let mut prim_scored: HashMap<ChapterRef, Vec<(u8, usize, String, u64)>> = HashMap::new();
        let mut also_scored: HashMap<ChapterRef, Vec<(usize, String, u64)>> = HashMap::new();

        for v in doc.videos {
            let Some(bid) = v.bible_com_id else {
                continue;
            };
            let title = v.title.trim().to_string();
            let mut tagged_chapters: HashSet<ChapterRef> = HashSet::new();
            let mut book_only: HashSet<u8> = HashSet::new();
            for pid in &v.passage_ids {
                if let Some((book, ch_opt)) = parse_usfm_passage(pid) {
                    if let Some(ch) = ch_opt {
                        tagged_chapters.insert(ChapterRef::new(book, ch));
                    } else {
                        book_only.insert(book);
                    }
                }
            }

            let title_refs = extract_title_chapter_refs(&title);
            let entry = VideoEntry {
                bible_com_id: bid,
                title: title.clone(),
                runtime_secs: v.runtime.unwrap_or(0),
                orientation: v.orientation.unwrap_or_else(|| "landscape".into()),
                playlists: playlists_by_vid.remove(&bid).unwrap_or_default(),
                chapter_count: tagged_chapters.len(),
            };
            self.videos.insert(bid, entry);

            for &ch in &tagged_chapters {
                let (is_primary, tier) =
                    classify_video_for_chapter(ch, &title_refs, &tagged_chapters);
                if is_primary {
                    prim_scored.entry(ch).or_default().push((
                        tier,
                        tagged_chapters.len(),
                        title.to_lowercase(),
                        bid,
                    ));
                } else {
                    also_scored.entry(ch).or_default().push((
                        tagged_chapters.len(),
                        title.to_lowercase(),
                        bid,
                    ));
                }
            }

            for book in book_only {
                if !tagged_chapters.iter().any(|c| c.book == book) {
                    let list = self.book_overviews.entry(book).or_default();
                    if !list.contains(&bid) {
                        list.push(bid);
                    }
                }
            }
        }

        for (ch, mut rows) in prim_scored {
            rows.sort();
            self.chapter_primary
                .insert(ch, rows.into_iter().map(|r| r.3).collect());
        }
        for (ch, mut rows) in also_scored {
            rows.sort();
            self.chapter_also
                .insert(ch, rows.into_iter().map(|r| r.2).collect());
        }
        self.has_videos = !self.videos.is_empty();
        Ok(())
    }

    pub fn load_votd_json(&mut self, json: &str) -> anyhow::Result<()> {
        let doc: VotdFile = serde_json::from_str(json)?;
        let year = doc.year.unwrap_or(2026);
        for row in doc.days {
            if row.day == 0 || row.day > 366 {
                continue;
            }
            if let Some((book, Some(ch))) = parse_usfm_passage(&row.passage_id) {
                let cref = ChapterRef::new(book, ch);
                self.votd.entry(cref).or_default().push(VotdFlag {
                    day: row.day,
                    date_label: format_day_of_year(year, row.day),
                    passage_id: row.passage_id.trim().to_uppercase(),
                    has_art: row.has_art.unwrap_or(false),
                });
            }
            if let Some(daily) = DailyPassage::parse_usfm(&row.passage_id) {
                self.votd_by_day.insert(row.day, daily);
            }
        }
        for list in self.votd.values_mut() {
            list.sort_by_key(|f| f.day);
        }
        if !self.votd.is_empty() {
            self.has_flags = true;
        }
        Ok(())
    }

    pub fn load_trending_json(&mut self, json: &str) -> anyhow::Result<()> {
        let doc: TrendingFile = serde_json::from_str(json)?;
        for q in doc.queries {
            let text = q.text.trim();
            if text.is_empty() {
                continue;
            }
            for (book, c1, c2) in extract_title_chapter_refs(text) {
                let max_ch = bible_core::book_by_num(book).map_or(0, |b| b.chapters);
                for ch in c1..=c2.min(max_ch) {
                    let cref = ChapterRef::new(book, ch);
                    let list = self.trending.entry(cref).or_default();
                    if !list.iter().any(|existing| existing == text) {
                        list.push(text.to_string());
                    }
                }
            }
        }
        if !self.trending.is_empty() {
            self.has_flags = true;
        }
        Ok(())
    }
}

fn find_votd_file(dir: &Path) -> Option<std::path::PathBuf> {
    let direct = dir.join("votd.json");
    if direct.is_file() {
        return Some(direct);
    }
    let mut matches: Vec<_> = std::fs::read_dir(dir)
        .ok()?
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| {
            p.file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| n.starts_with("votd-") && n.ends_with(".json"))
        })
        .collect();
    matches.sort();
    matches.pop()
}

fn find_trending_file(dir: &Path) -> Option<std::path::PathBuf> {
    let direct = dir.join("trending.json");
    if direct.is_file() {
        return Some(direct);
    }
    let sub = dir.join("trending");
    if sub.is_dir() {
        let mut matches: Vec<_> = std::fs::read_dir(&sub)
            .ok()?
            .filter_map(|e| e.ok().map(|e| e.path()))
            .filter(|p| p.extension().is_some_and(|e| e == "json"))
            .collect();
        matches.sort();
        return matches.pop();
    }
    None
}

fn parse_usfm_passage(pid: &str) -> Option<(u8, Option<u16>)> {
    let trimmed = pid.trim().to_uppercase();
    let mut parts = trimmed.split('.');
    let code = parts.next()?;
    let book = bible_core::book_by_code(code)?;
    let Some(ch_str) = parts.next() else {
        return Some((book.num, None));
    };
    let ch: u16 = ch_str.parse().ok()?;
    if ch == 0 || ch > book.chapters {
        return None;
    }
    Some((book.num, Some(ch)))
}

/// Extract explicit `(book_num, start_chapter, end_chapter)` mentions from a
/// title or trending query such as `"Matthew 5:3-16: Beatitudes"`, `"Genesis 1-11"`,
/// or `"psalms 91"`.
fn extract_title_chapter_refs(text: &str) -> Vec<(u8, u16, u16)> {
    let lower = text.trim().to_lowercase();
    let bytes = lower.as_bytes();
    let mut names: Vec<(String, u8)> = Vec::new();
    for b in &BOOKS {
        names.push((b.name.to_lowercase(), b.num));
        if b.code == "PSA" {
            names.push(("psalm".into(), b.num));
        } else if b.code == "SNG" {
            names.push(("song of solomon".into(), b.num));
        }
    }
    // Longest names first so "1 John" matches before "John".
    names.sort_by_key(|a| std::cmp::Reverse(a.0.len()));

    let mut used_ranges: Vec<(usize, usize)> = Vec::new();
    let mut hits = Vec::new();

    for (name, book_num) in &names {
        let mut search_from = 0usize;
        while let Some(rel) = lower[search_from..].find(name.as_str()) {
            let start = search_from + rel;
            let end = start + name.len();
            search_from = end;

            // Require word boundary before name.
            if start > 0 && bytes[start - 1].is_ascii_alphanumeric() {
                continue;
            }
            if used_ranges.iter().any(|&(a, b)| !(end <= a || start >= b)) {
                continue;
            }
            // Skip whitespace after book name, then parse chapter [ - end_chapter ].
            let mut pos = end;
            while pos < bytes.len() && bytes[pos].is_ascii_whitespace() {
                pos += 1;
            }
            if pos == end || pos >= bytes.len() || !bytes[pos].is_ascii_digit() {
                continue;
            }
            let (c1, next_pos) = parse_u16_prefix(&lower[pos..]);
            let mut span_end = pos + next_pos;
            let mut c2 = c1;

            // Check for chapter range `-M` or `–M` (not `:V`).
            let rest = &lower[span_end..];
            let trimmed_rest = rest.trim_start();
            let ws = rest.len() - trimmed_rest.len();
            if let Some(after_dash) = trimmed_rest
                .strip_prefix('-')
                .or_else(|| trimmed_rest.strip_prefix('–'))
            {
                let after_ws = after_dash.trim_start();
                let dash_ws = after_dash.len() - after_ws.len();
                let dash_bytes = trimmed_rest.len() - after_dash.len();
                if after_ws.as_bytes().first().is_some_and(u8::is_ascii_digit) {
                    let (end_ch, len2) = parse_u16_prefix(after_ws);
                    if end_ch >= c1 {
                        c2 = end_ch;
                    }
                    span_end += ws + dash_bytes + dash_ws + len2;
                }
            }
            // Reject if immediately followed by a letter (e.g. "1st").
            if span_end < bytes.len() && bytes[span_end].is_ascii_alphabetic() {
                continue;
            }
            if c1 > 0 {
                used_ranges.push((start, span_end));
                hits.push((*book_num, c1, c2));
            }
        }
    }
    hits
}

fn parse_u16_prefix(s: &str) -> (u16, usize) {
    let len = s.bytes().take_while(u8::is_ascii_digit).count();
    let val = s[..len].parse::<u16>().unwrap_or(0);
    (val, len)
}

fn classify_video_for_chapter(
    chapter: ChapterRef,
    title_refs: &[(u8, u16, u16)],
    tagged_chapters: &HashSet<ChapterRef>,
) -> (bool, u8) {
    if !title_refs.is_empty() {
        for &(rb, c1, c2) in title_refs {
            if rb == chapter.book && c1 <= chapter.chapter && chapter.chapter <= c2 {
                let span = c2 - c1 + 1;
                let tier = if span == 1 {
                    0
                } else if span <= 3 {
                    1
                } else {
                    2
                };
                return (true, tier);
            }
        }
        return (false, 255);
    }
    let same_book = tagged_chapters.iter().all(|c| c.book == chapter.book);
    if same_book && tagged_chapters.len() <= 3 {
        let tier = if tagged_chapters.len() == 1 { 0 } else { 1 };
        return (true, tier);
    }
    (false, 255)
}

/// Convert a 1-based day-of-year (e.g. 12 in 2026) into `"12 Jan"`.
pub fn format_day_of_year(year: u32, day: u16) -> String {
    let leap = (year.is_multiple_of(4) && !year.is_multiple_of(100)) || year.is_multiple_of(400);
    const MONTHS: [(&str, u16); 12] = [
        ("Jan", 31),
        ("Feb", 28),
        ("Mar", 31),
        ("Apr", 30),
        ("May", 31),
        ("Jun", 30),
        ("Jul", 31),
        ("Aug", 31),
        ("Sep", 30),
        ("Oct", 31),
        ("Nov", 30),
        ("Dec", 31),
    ];
    let mut rem = day.max(1);
    for (ix, &(name, base_len)) in MONTHS.iter().enumerate() {
        let len = if ix == 1 && leap {
            base_len + 1
        } else {
            base_len
        };
        if rem <= len {
            return format!("{rem} {name}");
        }
        rem -= len;
    }
    format!("{day} Dec")
}

#[derive(Deserialize)]
struct VideosFile {
    #[serde(default)]
    videos: Vec<RawVideo>,
    #[serde(default)]
    playlists: Vec<RawPlaylist>,
}

#[derive(Deserialize)]
struct RawVideo {
    #[serde(default)]
    title: String,
    #[serde(default)]
    passage_ids: Vec<String>,
    runtime: Option<u32>,
    orientation: Option<String>,
    bible_com_id: Option<u64>,
}

#[derive(Deserialize)]
struct RawPlaylist {
    #[serde(default)]
    title: String,
    #[serde(default)]
    videos: Vec<RawPlaylistVideo>,
}

#[derive(Deserialize)]
struct RawPlaylistVideo {
    bible_com_id: Option<u64>,
}

#[derive(Deserialize)]
struct VotdFile {
    year: Option<u32>,
    #[serde(default)]
    days: Vec<RawVotdDay>,
}

#[derive(Deserialize)]
struct RawVotdDay {
    day: u16,
    passage_id: String,
    has_art: Option<bool>,
}

#[derive(Deserialize)]
struct TrendingFile {
    #[serde(default)]
    queries: Vec<RawTrendingQuery>,
}

#[derive(Deserialize)]
struct RawTrendingQuery {
    text: String,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats_day_of_year_including_leap_years() {
        assert_eq!(format_day_of_year(2026, 1), "1 Jan");
        assert_eq!(format_day_of_year(2026, 12), "12 Jan");
        assert_eq!(format_day_of_year(2026, 60), "1 Mar");
        assert_eq!(format_day_of_year(2024, 60), "29 Feb");
        assert_eq!(format_day_of_year(2026, 365), "31 Dec");
    }

    #[test]
    fn classifies_primary_vs_also_mentions_and_flags() {
        let videos_json = r#"{
          "videos": [
            {"title": "Genesis 1\t", "passage_ids": ["GEN.1.1", "GEN.2.1", "GEN.3.15"], "runtime": 310, "orientation": "landscape", "bible_com_id": 1001},
            {"title": "John 1", "passage_ids": ["GEN.1.1", "JHN.1.1"], "runtime": 420, "orientation": "landscape", "bible_com_id": 1002},
            {"title": "Creation Theme", "passage_ids": ["GEN.1.1", "PSA.8.1", "JHN.1.1", "COL.1.16"], "runtime": 288, "orientation": "landscape", "bible_com_id": 1003},
            {"title": "Psalms Overview", "passage_ids": ["PSA"], "runtime": 500, "orientation": "landscape", "bible_com_id": 1004}
          ],
          "playlists": [
            {"title": "Visual Commentaries", "videos": [{"bible_com_id": 1001}, {"bible_com_id": 1002}]}
          ]
        }"#;
        let votd_json =
            r#"{"year": 2026, "days": [{"day": 12, "passage_id": "GEN.1.3", "has_art": true}]}"#;
        let trending_json = r#"{"queries": [{"text": "psalms 91"}, {"text": "genesis 1"}]}"#;

        let mut idx = CompanionIndex::default();
        idx.load_videos_json(videos_json).unwrap();
        idx.load_votd_json(votd_json).unwrap();
        idx.load_trending_json(trending_json).unwrap();

        let gen1 = idx.videos_for(ChapterRef::new(1, 1));
        assert_eq!(gen1.primary.len(), 1);
        assert_eq!(gen1.primary[0].title, "Genesis 1");
        assert_eq!(gen1.primary[0].formatted_runtime(), "5:10");
        assert_eq!(
            gen1.primary[0].watch_url(),
            "https://www.bible.com/en/videos/1001"
        );
        assert_eq!(gen1.primary[0].playlists, vec!["Visual Commentaries"]);
        assert_eq!(gen1.also_mentions.len(), 2);
        assert_eq!(gen1.also_mentions[0].title, "John 1");

        let jhn1 = idx.videos_for(ChapterRef::new(43, 1));
        assert_eq!(jhn1.primary.len(), 1);
        assert_eq!(jhn1.primary[0].title, "John 1");
        assert_eq!(jhn1.also_mentions.len(), 1);

        let psa34 = idx.videos_for(ChapterRef::new(19, 34));
        assert_eq!(psa34.chapter_count(), 0);
        assert_eq!(psa34.book_overviews.len(), 1);

        let gen1_flags = idx.flags_for(ChapterRef::new(1, 1));
        assert_eq!(gen1_flags.votd[0].label(), "Verse of the day on 12 Jan");
        assert!(gen1_flags.is_trending());

        let psa91_flags = idx.flags_for(ChapterRef::new(19, 91));
        assert!(psa91_flags.is_trending());
    }

    #[test]
    fn parses_daily_passage_single_and_range_and_looks_up_by_day() {
        assert_eq!(
            DailyPassage::parse_usfm("JHN.3.16"),
            Some(DailyPassage::new(43, 3, 16, 16))
        );
        assert_eq!(
            DailyPassage::parse_usfm("isa.43.18-19"),
            Some(DailyPassage::new(23, 43, 18, 19))
        );
        assert_eq!(
            DailyPassage::parse_usfm("2CO.4.16-2CO.4.18"),
            Some(DailyPassage::new(47, 4, 16, 18))
        );
        assert_eq!(DailyPassage::parse_usfm("ISA.43"), None);
        assert_eq!(DailyPassage::parse_usfm("ROM.8.38-ROM.9.1"), None);
        assert_eq!(DailyPassage::parse_usfm("ISA.43.19-18"), None);
        assert_eq!(DailyPassage::parse_usfm("ZZZ.1.1"), None);

        let range = DailyPassage::parse_usfm("ISA.43.18-19").unwrap();
        assert!(range.is_range());
        assert_eq!(range.label(), "Isaiah 43:18–19");
        assert_eq!(
            range.verses().collect::<Vec<_>>(),
            vec![VerseId::new(23, 43, 18), VerseId::new(23, 43, 19)]
        );
        assert_eq!(
            DailyPassage::parse_usfm("JHN.3.16").unwrap().label(),
            "John 3:16"
        );

        let votd_json = r#"{
          "year": 2026,
          "days": [
            {"day": 1, "passage_id": "ISA.43.18-19", "has_art": true},
            {"day": 2, "passage_id": "2CO.4.16", "has_art": false},
            {"day": 365, "passage_id": "JHN.3.16", "has_art": true}
          ]
        }"#;
        let mut idx = CompanionIndex::default();
        assert!(!idx.has_votd());
        idx.load_votd_json(votd_json).unwrap();
        assert!(idx.has_votd());
        assert_eq!(idx.votd_for_day(1), Some(DailyPassage::new(23, 43, 18, 19)));
        assert_eq!(idx.votd_for_day(2), Some(DailyPassage::new(47, 4, 16, 16)));
        assert_eq!(idx.votd_for_day(3), None);
        // Leap day 366 falls back to 365 when 366 is absent.
        assert_eq!(
            idx.votd_for_day(366),
            Some(DailyPassage::new(43, 3, 16, 16))
        );
        assert_eq!(idx.votd_for_day(0), None);
        assert_eq!(idx.votd_for_day(367), None);
    }
}
