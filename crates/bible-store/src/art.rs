//! Verse art for the chapters fetched so far this session. Held in memory only:
//! the images come from YouVersion or from the user's own bible-api, never from
//! files shipped with the app.

use std::collections::HashMap;

use bible_core::{ChapterRef, VerseSet};

use crate::companion::DailyPassage;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct VariantSize {
    pub width: u32,
    pub height: u32,
}

impl VariantSize {
    pub fn aspect_ratio(self) -> f32 {
        if self.height == 0 {
            1.0
        } else {
            self.width as f32 / self.height as f32
        }
    }
}

/// One verse-art image.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DesignMeta {
    /// Stable across sessions (image URLs are not), so it names the disk cache file.
    pub id: i64,
    pub book: u8,
    pub chapter: u16,
    pub v_start: u16,
    pub v_end: u16,
    pub size: VariantSize,
    /// Short-lived or rotating thumbnail URL.
    pub url: String,
    pub attribution: String,
}

impl DesignMeta {
    pub fn chapter_ref(&self) -> ChapterRef {
        ChapterRef::new(self.book, self.chapter)
    }

    pub fn covers_verse(&self, verse: u16) -> bool {
        self.v_start <= verse && verse <= self.v_end
    }
}

/// FNV-1a over `parts`, kept positive. Stable across builds, unlike `std`'s hasher.
pub fn stable_id(parts: &[&str]) -> i64 {
    let mut hash = 0xcbf2_9ce4_8422_2325_u64;
    for part in parts {
        for byte in part.bytes().chain([0]) {
            hash ^= u64::from(byte);
            hash = hash.wrapping_mul(0x100_0000_01b3);
        }
    }
    (hash >> 1) as i64
}

/// Art by chapter. A chapter that was fetched and has none is stored as empty.
#[derive(Debug, Default, Clone)]
pub struct ArtIndex {
    chapters: HashMap<ChapterRef, Vec<DesignMeta>>,
}

impl ArtIndex {
    pub fn is_empty(&self) -> bool {
        self.chapters.values().all(Vec::is_empty)
    }

    pub fn is_loaded(&self, chapter: ChapterRef) -> bool {
        self.chapters.contains_key(&chapter)
    }

    pub fn set_chapter(&mut self, chapter: ChapterRef, mut designs: Vec<DesignMeta>) {
        designs.retain(|d| d.chapter_ref() == chapter);
        designs.sort_by_key(|d| (d.v_start, d.v_end));
        self.chapters.insert(chapter, designs);
    }

    pub fn forget(&mut self, chapter: ChapterRef) {
        self.chapters.remove(&chapter);
    }

    pub fn chapter_count(&self, chapter: ChapterRef) -> usize {
        self.chapters.get(&chapter).map_or(0, Vec::len)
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

#[cfg(test)]
mod tests {
    use super::*;

    fn design(id: i64, v_start: u16, v_end: u16) -> DesignMeta {
        DesignMeta {
            id,
            book: 43,
            chapter: 1,
            v_start,
            v_end,
            size: VariantSize {
                width: 1280,
                height: 1280,
            },
            url: String::new(),
            attribution: String::new(),
        }
    }

    #[test]
    fn stores_sorts_and_matches_passages() {
        let chapter = ChapterRef::new(43, 1);
        let mut index = ArtIndex::default();
        assert!(!index.is_loaded(chapter));
        index.set_chapter(chapter, vec![design(2, 5, 5), design(1, 1, 2)]);
        assert!(index.is_loaded(chapter));
        assert_eq!(index.chapter_designs(chapter)[0].id, 1);
        assert_eq!(
            index
                .exact_passage_designs(DailyPassage::new(43, 1, 1, 2))
                .len(),
            1
        );
        assert!(
            index
                .exact_passage_designs(DailyPassage::new(43, 1, 1, 1))
                .is_empty()
        );
        assert!(index.verses_with_art(chapter).contains(2));
        index.set_chapter(chapter, Vec::new());
        assert!(index.is_loaded(chapter) && index.is_empty());
    }

    #[test]
    fn ids_are_stable_and_distinct() {
        assert_eq!(stable_id(&["a", "b"]), stable_id(&["a", "b"]));
        assert_ne!(stable_id(&["a", "b"]), stable_id(&["ab", ""]));
        assert!(stable_id(&["a"]) >= 0);
    }
}
