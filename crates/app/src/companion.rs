//! App-wide `Companion` global: optional personal verse-art index (`art.db`),
//! videos/VOTD/trending metadata (`videos.json`, `votd.json`, `trending.json`),
//! keyless CDN fetcher with `Cache-Control` disk cache, and decoded thumbnail LRU.
//!
//! When no personal data files exist on disk, `Companion` stays empty and the
//! app makes zero network requests and renders identically to a public build.

use std::collections::{HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use bible_core::{ChapterRef, VerseSet};
use bible_store::{
    ArtIndex, ArtStore, ChapterFlags, ChapterVideos, CompanionIndex, DailyPassage, DesignMeta,
    VariantSize,
};
use bible_youversion::{ArtCache, ArtCacheKey, ArtSize, CacheStats, CdnError};
use gpui_kit::{App, AppContext as _, BorrowAppContext as _, Global, Image, ImageFormat, Task};

use crate::library::{ImageLoadMode, Settings, art_cache_dir, personal_data_dir};

const MAX_IN_MEMORY_THUMBS: usize = 60;
const MAX_CONCURRENT_FETCHES: usize = 4;
const MAX_CONSECUTIVE_FAILURES: u8 = 3;

#[derive(Clone)]
pub enum ThumbState {
    Loading,
    Ready(Arc<Image>),
    Unavailable,
    Offline,
}

type ThumbKey = (i64, u32, u32);

pub struct Companion {
    art_db_path: Option<PathBuf>,
    art_index: ArtIndex,
    companion: CompanionIndex,
    cache: Arc<ArtCache>,
    thumbs: HashMap<ThumbKey, ThumbState>,
    thumb_lru: VecDeque<ThumbKey>,
    chapter_failures: HashMap<ChapterRef, u8>,
    fetch_chapter: Option<ChapterRef>,
    /// Active background fetch tasks; dropping cancels in-flight chapter work.
    fetch_tasks: Vec<Task<()>>,
    /// Generation counter so results from a cancelled chapter batch are ignored.
    fetch_gen: u64,
}

impl Global for Companion {}

impl Companion {
    /// Load personal data from `personal_data_dir()`, if present.
    pub fn load(cache_mb: u32) -> Self {
        let cache_dir =
            art_cache_dir().unwrap_or_else(|| std::env::temp_dir().join("BibleReader-art-cache"));
        match personal_data_dir() {
            Some(dir) => Self::from_dir(&dir, cache_dir, cache_mb),
            None => Self::empty(cache_dir, cache_mb),
        }
    }

    pub fn empty(cache_dir: PathBuf, cache_mb: u32) -> Self {
        Self {
            art_db_path: None,
            art_index: ArtIndex::default(),
            companion: CompanionIndex::default(),
            cache: Arc::new(ArtCache::open(cache_dir, cache_mb)),
            thumbs: HashMap::new(),
            thumb_lru: VecDeque::new(),
            chapter_failures: HashMap::new(),
            fetch_chapter: None,
            fetch_tasks: Vec::new(),
            fetch_gen: 0,
        }
    }

    /// Load personal data from an explicit directory (also used by tests).
    pub fn from_dir(dir: &Path, cache_dir: PathBuf, cache_mb: u32) -> Self {
        let mut this = Self::empty(cache_dir, cache_mb);
        let art_path = dir.join("art.db");
        if art_path.is_file() {
            match ArtStore::open(&art_path).and_then(|s| s.load_index()) {
                Ok(idx) => {
                    this.art_db_path = Some(art_path);
                    this.art_index = idx;
                }
                Err(err) => {
                    eprintln!("warning: could not load {}: {err:#}", art_path.display());
                }
            }
        }
        this.companion = CompanionIndex::load_dir(dir);
        this
    }

    pub fn has_art(&self) -> bool {
        !self.art_index.is_empty()
    }

    pub fn has_videos(&self) -> bool {
        self.companion.has_videos()
    }

    pub fn index(&self) -> &CompanionIndex {
        &self.companion
    }

    pub fn has_any(&self) -> bool {
        self.has_art() || self.companion.has_any()
    }

    pub fn chapter_has_art(&self, chapter: ChapterRef) -> bool {
        self.art_index.chapter_has_art(chapter)
    }

    pub fn chapter_art_count(&self, chapter: ChapterRef) -> usize {
        self.art_index.chapter_count(chapter)
    }

    pub fn chapter_designs(&self, chapter: ChapterRef) -> &[DesignMeta] {
        self.art_index.chapter_designs(chapter)
    }

    pub fn exact_passage_designs(&self, passage: DailyPassage) -> Vec<DesignMeta> {
        self.art_index
            .exact_passage_designs(passage)
            .into_iter()
            .cloned()
            .collect()
    }

    pub fn verses_with_art(&self, chapter: ChapterRef) -> VerseSet {
        self.art_index.verses_with_art(chapter)
    }

    pub fn chapter_video_count(&self, chapter: ChapterRef) -> usize {
        self.companion.chapter_video_count(chapter)
    }

    pub fn chapter_videos(&self, chapter: ChapterRef) -> ChapterVideos {
        self.companion.videos_for(chapter)
    }

    pub fn chapter_flags(&self, chapter: ChapterRef) -> ChapterFlags {
        self.companion.flags_for(chapter)
    }

    pub fn thumb_state(&self, design_id: i64, size: VariantSize) -> Option<&ThumbState> {
        self.thumbs.get(&(design_id, size.width, size.height))
    }

    pub fn cache_stats(&self) -> CacheStats {
        self.cache.stats()
    }

    pub fn set_cache_mb(&self, max_mb: u32) {
        self.cache.set_max_mb(max_mb);
    }

    pub fn clear_cache(&mut self) {
        self.cancel_fetches();
        self.cache.clear();
        self.thumbs.clear();
        self.thumb_lru.clear();
        self.chapter_failures.clear();
    }

    /// Cancel pending fetches (e.g. when changing chapters or closing the Images panel).
    pub fn cancel_fetches(&mut self) {
        self.fetch_gen = self.fetch_gen.wrapping_add(1);
        self.fetch_tasks.clear();
        self.fetch_chapter = None;
        self.thumbs.retain(|_, v| !matches!(v, ThumbState::Loading));
    }

    pub fn reset_chapter_failures(&mut self, chapter: ChapterRef) {
        self.chapter_failures.remove(&chapter);
        // Clear offline states so reopening / retry tries again.
        self.thumbs.retain(|_, v| !matches!(v, ThumbState::Offline));
    }

    fn insert_thumb(&mut self, key: ThumbKey, state: ThumbState) {
        let is_ready = matches!(state, ThumbState::Ready(_));
        self.thumbs.insert(key, state);
        if is_ready {
            self.thumb_lru.retain(|k| *k != key);
            self.thumb_lru.push_back(key);
            while self.thumb_lru.len() > MAX_IN_MEMORY_THUMBS {
                if let Some(oldest) = self.thumb_lru.pop_front() {
                    self.thumbs.remove(&oldest);
                }
            }
        }
    }
}

/// Request thumbnail fetches for `variants` of `chapter`.
///
/// Obeys `Settings.verse_art.load_images`:
/// - `Never`: serves only already-cached fresh disk entries; zero network calls.
/// - `OnOpen`: fetches up to 4 at a time via `ArtCache` (which honors `Cache-Control`
///   and ETag revalidation). Stops after 3 straight network failures for a chapter.
pub fn request_thumbs(chapter: ChapterRef, variants: Vec<(i64, VariantSize)>, cx: &mut App) {
    let load_mode = cx.global::<Settings>().verse_art.load_images;

    let (art_db_path, cache, generation, to_fetch) = cx.update_global::<Companion, _>(|c, _| {
        if c.fetch_chapter != Some(chapter) {
            c.cancel_fetches();
            c.fetch_chapter = Some(chapter);
        }
        let failures = c.chapter_failures.get(&chapter).copied().unwrap_or(0);
        let paused = failures >= MAX_CONSECUTIVE_FAILURES;

        let mut pending = Vec::new();
        for (design_id, size) in variants {
            let key = (design_id, size.width, size.height);
            if c.thumbs.contains_key(&key) {
                continue;
            }
            // Instant hit from fresh disk cache even in offline mode.
            let cache_key = ArtCacheKey {
                design_id,
                width: size.width,
                height: size.height,
                size: ArtSize::Thumb,
            };
            if let Some(bytes) = c.cache.read_fresh(cache_key) {
                let image = Arc::new(Image::from_bytes(ImageFormat::Jpeg, bytes));
                c.insert_thumb(key, ThumbState::Ready(image));
                continue;
            }
            if load_mode == ImageLoadMode::Never || paused {
                continue;
            }
            c.thumbs.insert(key, ThumbState::Loading);
            pending.push((design_id, size));
        }
        (
            c.art_db_path.clone(),
            Arc::clone(&c.cache),
            c.fetch_gen,
            pending,
        )
    });

    if to_fetch.is_empty() {
        return;
    }
    let Some(art_db_path) = art_db_path else {
        return;
    };

    // Split work into at most MAX_CONCURRENT_FETCHES worker tasks.
    let worker_count = to_fetch.len().min(MAX_CONCURRENT_FETCHES);
    let mut buckets: Vec<Vec<(i64, VariantSize)>> = vec![Vec::new(); worker_count];
    for (ix, item) in to_fetch.into_iter().enumerate() {
        buckets[ix % worker_count].push(item);
    }

    let mut tasks = Vec::with_capacity(worker_count);
    for batch in buckets {
        let db_path = art_db_path.clone();
        let cache = Arc::clone(&cache);
        let task = cx.spawn(async move |cx| {
            for (design_id, size) in batch {
                let paused = cx.read_global::<Companion, _>(|c, _| {
                    c.fetch_gen != generation
                        || c.chapter_failures.get(&chapter).copied().unwrap_or(0)
                            >= MAX_CONSECUTIVE_FAILURES
                });
                if paused {
                    break;
                }

                let db_path_bg = db_path.clone();
                let cache_bg = Arc::clone(&cache);
                let result = cx
                    .background_spawn(async move {
                        let store = ArtStore::open(&db_path_bg)
                            .map_err(|e| CdnError::Network(e.to_string()))?;
                        let url = store
                            .variant_url(design_id, size.width, size.height, Some("thumb"))
                            .map_err(|e| CdnError::Network(e.to_string()))?
                            .ok_or(CdnError::Unavailable(404))?;
                        let key = ArtCacheKey {
                            design_id,
                            width: size.width,
                            height: size.height,
                            size: ArtSize::Thumb,
                        };
                        cache_bg.fetch(key, &url)
                    })
                    .await;

                cx.update_global::<Companion, _>(|c, _| {
                    if c.fetch_gen != generation {
                        return;
                    }
                    let key = (design_id, size.width, size.height);
                    match result {
                        Ok(fetched) => {
                            c.chapter_failures.remove(&chapter);
                            let image =
                                Arc::new(Image::from_bytes(ImageFormat::Jpeg, fetched.bytes));
                            c.insert_thumb(key, ThumbState::Ready(image));
                        }
                        Err(CdnError::Unavailable(_)) => {
                            c.insert_thumb(key, ThumbState::Unavailable);
                        }
                        Err(CdnError::Network(_)) => {
                            let count = c.chapter_failures.entry(chapter).or_insert(0);
                            *count = count.saturating_add(1);
                            c.insert_thumb(key, ThumbState::Offline);
                        }
                    }
                });
            }
        });
        tasks.push(task);
    }

    cx.update_global::<Companion, _>(|c, _| {
        if c.fetch_gen == generation {
            c.fetch_tasks.extend(tasks);
        }
    });
}

/// Convert `0xRRGGBB` to GPUI `Hsla` for zero-jump placeholder cards.
pub fn color_from_rgb(rgb: u32) -> gpui_kit::Hsla {
    let r = ((rgb >> 16) & 0xff) as f32 / 255.0;
    let g = ((rgb >> 8) & 0xff) as f32 / 255.0;
    let b = (rgb & 0xff) as f32 / 255.0;
    gpui_kit::Rgba { r, g, b, a: 1.0 }.into()
}
