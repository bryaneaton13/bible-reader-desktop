//! SQLite storage for translations.
//!
//! One read-only database file per translation, produced by `bible-import`.

pub mod art;
pub mod companion;
pub mod fuzzy;
pub mod search;
pub mod study;
pub mod user;

use std::ops::RangeInclusive;
use std::path::Path;

use anyhow::{Context as _, Result};
use bible_core::{Block, ChapterRef, Note, NoteKind, VerseId};
use rusqlite::{Connection, OpenFlags, OptionalExtension, params};

pub use art::{
    ArtIndex, ArtMeta, ArtStore, ArtWriter, DesignMeta, NewDesign, NewVariant, VariantSize,
};
pub use companion::{
    ChapterFlags, ChapterVideos, CompanionIndex, DailyPassage, VideoEntry, VotdFlag,
};
pub use search::{MatchMode, ParsedQuery, Results, SearchRequest, search};
pub use study::{BOOST_STRENGTH, Passage, Study, StudyWriter, Topic, TopicMatch};
pub use user::{NewSaved, SavedVerse, UserStore};

pub const SCHEMA_VERSION: &str = "2";

const SCHEMA: &str = "
CREATE TABLE meta(key TEXT PRIMARY KEY, value TEXT NOT NULL);
CREATE TABLE chapter(
    book INTEGER NOT NULL,
    chapter INTEGER NOT NULL,
    content TEXT NOT NULL,               -- JSON Vec<Block>
    PRIMARY KEY(book, chapter)
) WITHOUT ROWID;
CREATE TABLE verse(
    id INTEGER PRIMARY KEY,              -- VerseId (BBCCCVVV)
    end_verse INTEGER,                   -- set for merged ranges
    text TEXT NOT NULL
);
CREATE TABLE note(
    id INTEGER PRIMARY KEY,
    verse_id INTEGER NOT NULL,
    kind TEXT NOT NULL,                  -- footnote | cross_reference
    text TEXT NOT NULL
);
-- Porter stemming (loved finds love); accents are ignored.
CREATE VIRTUAL TABLE verse_fts USING fts5(
    text, content='verse', content_rowid='id',
    tokenize='porter unicode61 remove_diacritics 2'
);
";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TranslationInfo {
    pub abbrev: String,
    pub name: String,
    pub copyright: String,
}

#[derive(Debug, Clone, PartialEq)]
pub struct SearchHit {
    pub verse: VerseId,
    pub text: String,
    /// Ranking score from [`search`]; higher is better. 0 for plain lookups.
    pub score: f32,
    /// The verse is also listed under a topic the query matched.
    pub in_topic: bool,
}

/// Writes a new translation database. Used only by the importer.
pub struct TranslationWriter {
    conn: Connection,
}

impl TranslationWriter {
    pub fn create(path: &Path, info: &TranslationInfo) -> Result<Self> {
        if path.exists() {
            std::fs::remove_file(path).with_context(|| format!("removing {}", path.display()))?;
        }
        let conn = Connection::open(path)?;
        conn.execute_batch("PRAGMA journal_mode = OFF; PRAGMA synchronous = OFF;")?;
        conn.execute_batch(SCHEMA)?;
        conn.execute_batch("BEGIN")?;
        for (key, value) in [
            ("schema_version", SCHEMA_VERSION),
            ("abbrev", info.abbrev.as_str()),
            ("name", info.name.as_str()),
            ("copyright", info.copyright.as_str()),
        ] {
            conn.execute("INSERT INTO meta VALUES (?1, ?2)", params![key, value])?;
        }
        Ok(Self { conn })
    }

    pub fn add_chapter(&self, chapter: ChapterRef, blocks: &[Block]) -> Result<()> {
        let json = serde_json::to_string(blocks)?;
        self.conn.execute(
            "INSERT INTO chapter VALUES (?1, ?2, ?3)",
            params![chapter.book, chapter.chapter, json],
        )?;
        Ok(())
    }

    pub fn add_verse(&self, id: VerseId, end_verse: Option<u16>, text: &str) -> Result<()> {
        self.conn.execute(
            "INSERT INTO verse VALUES (?1, ?2, ?3)",
            params![id.0, end_verse, text],
        )?;
        Ok(())
    }

    pub fn add_note(&self, note: &Note) -> Result<()> {
        let kind = match note.kind {
            NoteKind::Footnote => "footnote",
            NoteKind::CrossReference => "cross_reference",
        };
        self.conn.execute(
            "INSERT INTO note VALUES (?1, ?2, ?3, ?4)",
            params![note.id, note.verse.0, kind, note.text],
        )?;
        Ok(())
    }

    pub fn finish(self) -> Result<()> {
        self.conn.execute_batch(
            "INSERT INTO verse_fts(verse_fts) VALUES ('rebuild');
             COMMIT;
             VACUUM;",
        )?;
        Ok(())
    }
}

/// Read-only handle to one translation database.
pub struct Translation {
    conn: Connection,
    vocab: std::sync::OnceLock<fuzzy::Vocabulary>,
    pub info: TranslationInfo,
}

impl Translation {
    pub fn open(path: &Path) -> Result<Self> {
        let conn = Connection::open_with_flags(
            path,
            OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
        )
        .with_context(|| format!("opening {}", path.display()))?;
        let meta = |key: &str| -> Result<String> {
            conn.query_row("SELECT value FROM meta WHERE key = ?1", [key], |r| r.get(0))
                .with_context(|| format!("missing meta key {key}"))
        };
        let info = TranslationInfo {
            abbrev: meta("abbrev")?,
            name: meta("name")?,
            copyright: meta("copyright")?,
        };
        Ok(Self {
            conn,
            info,
            vocab: Default::default(),
        })
    }

    /// Every word the translation uses, for spelling correction. Built on
    /// first use (tens of milliseconds).
    pub fn vocabulary(&self) -> &fuzzy::Vocabulary {
        self.vocab.get_or_init(|| {
            let texts: Vec<String> = self
                .conn
                .prepare("SELECT text FROM verse")
                .and_then(|mut s| s.query_map([], |r| r.get(0))?.collect())
                .unwrap_or_default();
            fuzzy::Vocabulary::from_texts(texts.iter().map(String::as_str))
        })
    }

    pub fn chapter(&self, chapter: ChapterRef) -> Result<Option<Vec<Block>>> {
        let json: Option<String> = self
            .conn
            .query_row(
                "SELECT content FROM chapter WHERE book = ?1 AND chapter = ?2",
                params![chapter.book, chapter.chapter],
                |r| r.get(0),
            )
            .optional()?;
        json.map(|j| serde_json::from_str(&j).map_err(Into::into))
            .transpose()
    }

    pub fn verse_text(&self, id: VerseId) -> Result<Option<String>> {
        Ok(self
            .conn
            .query_row("SELECT text FROM verse WHERE id = ?1", [id.0], |r| r.get(0))
            .optional()?)
    }

    pub fn notes_for_chapter(&self, chapter: ChapterRef) -> Result<Vec<Note>> {
        let lo = VerseId::new(chapter.book, chapter.chapter, 0).0;
        let hi = VerseId::new(chapter.book, chapter.chapter, 999).0;
        let mut stmt = self.conn.prepare_cached(
            "SELECT id, verse_id, kind, text FROM note WHERE verse_id BETWEEN ?1 AND ?2 ORDER BY id",
        )?;
        let rows = stmt.query_map([lo, hi], |r| {
            let kind: String = r.get(2)?;
            Ok(Note {
                id: r.get(0)?,
                verse: VerseId(r.get(1)?),
                kind: if kind == "cross_reference" {
                    NoteKind::CrossReference
                } else {
                    NoteKind::Footnote
                },
                text: r.get(3)?,
            })
        })?;
        rows.collect::<Result<_, _>>().map_err(Into::into)
    }

    /// Full-text search. Each whitespace-separated word must appear;
    /// the last word matches as a prefix so results show while typing.
    pub fn search(&self, query: &str, limit: usize) -> Result<Vec<SearchHit>> {
        self.search_in(query, 1..=u8::MAX, limit)
    }

    /// Like [`search`](Self::search), limited to books `books` (canonical
    /// numbers, inclusive). Verse ids sort by book, so this is a range scan.
    pub fn search_in(
        &self,
        query: &str,
        books: RangeInclusive<u8>,
        limit: usize,
    ) -> Result<Vec<SearchHit>> {
        let Some(fts_query) = fts_query(query) else {
            return Ok(Vec::new());
        };
        let lo = VerseId::new(*books.start(), 0, 0).0;
        let hi = VerseId::new(*books.end(), 999, 999).0;
        let mut stmt = self.conn.prepare_cached(
            "SELECT id, text FROM verse
             WHERE id BETWEEN ?2 AND ?3
               AND id IN (SELECT rowid FROM verse_fts WHERE verse_fts MATCH ?1)
             ORDER BY id LIMIT ?4",
        )?;
        let rows = stmt.query_map(params![fts_query, lo, hi, limit as i64], |r| {
            Ok(SearchHit {
                verse: VerseId(r.get(0)?),
                text: r.get(1)?,
                score: 0.,
                in_topic: false,
            })
        })?;
        rows.collect::<Result<_, _>>().map_err(Into::into)
    }

    /// Matches for an FTS5 expression with their bm25 rank (lower is better),
    /// best first. Used by [`search`].
    pub(crate) fn fts_candidates(
        &self,
        expr: &str,
        books: RangeInclusive<u8>,
        limit: usize,
    ) -> Result<Vec<(SearchHit, f64)>> {
        let lo = VerseId::new(*books.start(), 0, 0).0;
        let hi = VerseId::new(*books.end(), 999, 999).0;
        let mut stmt = self.conn.prepare_cached(
            "SELECT v.id, v.text, bm25(verse_fts) AS rank
             FROM verse_fts JOIN verse v ON v.id = verse_fts.rowid
             WHERE verse_fts MATCH ?1 AND v.id BETWEEN ?2 AND ?3
             ORDER BY rank LIMIT ?4",
        )?;
        let rows = stmt.query_map(params![expr, lo, hi, limit as i64], |r| {
            Ok((
                SearchHit {
                    verse: VerseId(r.get(0)?),
                    text: r.get(1)?,
                    score: 0.,
                    in_topic: false,
                },
                r.get::<_, f64>(2)?,
            ))
        })?;
        rows.collect::<Result<_, _>>().map_err(Into::into)
    }

    /// Text of a passage: up to `max_verses` verses joined by spaces, with
    /// "…" when the passage is longer.
    pub fn passage_text(&self, passage: &Passage, max_verses: usize) -> Option<String> {
        let verses = passage.verses();
        let mut parts = Vec::new();
        for id in verses.iter().take(max_verses) {
            if let Ok(Some(text)) = self.verse_text(*id) {
                parts.push(text);
            }
        }
        if parts.is_empty() {
            return None;
        }
        let mut text = parts.join(" ");
        if verses.len() > max_verses || passage.start.chapter_ref() != passage.end.chapter_ref() {
            text.push('…');
        }
        Some(text)
    }

    /// Text of a daily verse or same-chapter verse range, joined by spaces.
    pub fn daily_passage_text(&self, passage: DailyPassage) -> Option<String> {
        let mut parts = Vec::new();
        for id in passage.verses() {
            if let Ok(Some(text)) = self.verse_text(id) {
                let trimmed = text.trim();
                if !trimmed.is_empty() {
                    parts.push(trimmed.to_string());
                }
            }
        }
        if parts.is_empty() {
            None
        } else {
            Some(parts.join(" "))
        }
    }

    pub fn verse_count(&self) -> Result<u32> {
        Ok(self
            .conn
            .query_row("SELECT count(*) FROM verse", [], |r| r.get(0))?)
    }
}

/// Turn free text into a safe FTS5 query: quoted terms, last one as prefix.
fn fts_query(input: &str) -> Option<String> {
    let words: Vec<String> = input
        .split_whitespace()
        .map(|w| {
            w.chars()
                .filter(|c| c.is_alphanumeric() || *c == '\'')
                .collect::<String>()
        })
        .filter(|w| !w.is_empty())
        .collect();
    let (last, rest) = words.split_last()?;
    let mut parts: Vec<String> = rest.iter().map(|w| format!("\"{w}\"")).collect();
    parts.push(format!("\"{last}\"*"));
    Some(parts.join(" "))
}

#[cfg(test)]
mod tests {
    use super::*;
    use bible_core::{BlockKind, Span, TextStyle};

    fn sample_db(dir: &Path) -> Translation {
        let path = dir.join("t.sqlite");
        let info = TranslationInfo {
            abbrev: "TST".into(),
            name: "Test".into(),
            copyright: "Public domain".into(),
        };
        let w = TranslationWriter::create(&path, &info).unwrap();
        let mut block = Block::new(BlockKind::Paragraph);
        block.spans.push(Span::Verse { num: 16, end: None });
        block.push_text("For God so loved the world", TextStyle::default());
        w.add_chapter(ChapterRef::new(43, 3), &[block]).unwrap();
        w.add_verse(VerseId::new(43, 3, 16), None, "For God so loved the world")
            .unwrap();
        w.add_verse(VerseId::new(1, 1, 1), None, "In the beginning God created")
            .unwrap();
        w.add_note(&Note {
            id: 1,
            kind: NoteKind::Footnote,
            verse: VerseId::new(43, 3, 16),
            text: "Or only begotten".into(),
        })
        .unwrap();
        w.finish().unwrap();
        Translation::open(&path).unwrap()
    }

    #[test]
    fn round_trip_and_search() {
        let dir = std::env::temp_dir().join(format!("bible-store-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let t = sample_db(&dir);

        assert_eq!(t.info.abbrev, "TST");
        let blocks = t.chapter(ChapterRef::new(43, 3)).unwrap().unwrap();
        assert_eq!(blocks[0].kind, BlockKind::Paragraph);
        assert!(t.chapter(ChapterRef::new(43, 4)).unwrap().is_none());

        let hits = t.search("god lov", 10).unwrap();
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].verse, VerseId::new(43, 3, 16));
        assert_eq!(t.search("god", 10).unwrap().len(), 2);
        assert!(t.search("  \"*", 10).unwrap().is_empty());
        // Scoped to the New Testament (books 40..=66) or one book.
        assert_eq!(t.search_in("god", 40..=66, 10).unwrap().len(), 1);
        assert_eq!(t.search_in("god", 1..=1, 10).unwrap().len(), 1);
        assert!(t.search_in("god", 2..=39, 10).unwrap().is_empty());

        let notes = t.notes_for_chapter(ChapterRef::new(43, 3)).unwrap();
        assert_eq!(notes.len(), 1);
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn daily_passage_text_joins_verse_ranges() {
        let dir =
            std::env::temp_dir().join(format!("bible-store-daily-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("d.sqlite");
        let info = TranslationInfo {
            abbrev: "TST".into(),
            name: "Test".into(),
            copyright: "Public domain".into(),
        };
        let w = TranslationWriter::create(&path, &info).unwrap();
        w.add_verse(VerseId::new(23, 43, 18), None, "Forget the former things.")
            .unwrap();
        w.add_verse(
            VerseId::new(23, 43, 19),
            None,
            "See, I am doing a new thing.",
        )
        .unwrap();
        w.finish().unwrap();

        let t = Translation::open(&path).unwrap();
        assert_eq!(
            t.daily_passage_text(DailyPassage::new(23, 43, 18, 18))
                .as_deref(),
            Some("Forget the former things.")
        );
        assert_eq!(
            t.daily_passage_text(DailyPassage::new(23, 43, 18, 19))
                .as_deref(),
            Some("Forget the former things. See, I am doing a new thing.")
        );
        assert_eq!(
            t.daily_passage_text(DailyPassage::new(23, 43, 20, 20)),
            None
        );
        std::fs::remove_dir_all(&dir).ok();
    }
}
