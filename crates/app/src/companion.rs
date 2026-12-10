//! App-wide `Companion` global: verse art, videos and the Verse of the Day
//! calendar, loaded with the person's YouVersion app key.
//!
//! With no key it stays empty: no requests, and the app looks as it does
//! without it. With a key, data comes straight from YouVersion, or from the
//! person's own bible-api server when one is set in Settings (see
//! `bible_youversion::feed`). Nothing from YouVersion ships with the app.

use std::collections::{HashMap, HashSet, VecDeque};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use bible_core::{ChapterRef, VerseId, VerseSet};
use bible_store::feeds::{self, Calendar, ServerChapter};
use bible_store::{
    ArtIndex, CatalogVideo, ChapterFlags, ChapterVideos, CompanionIndex, DailyPassage, DesignMeta,
};
use bible_youversion::{
    ArtCache, ArtCacheKey, ArtSize, Cache, CacheStats, CdnError, Error, Feed, server_base,
};
use chrono::{Datelike as _, NaiveDate};
use gpui_kit::{App, AppContext as _, BorrowAppContext as _, Global, Image, ImageFormat, Task};

use crate::library::{ImageLoadMode, Settings, art_cache_dir, current_translation, support_dir};

/// Most cards shown for one chapter; the rest are counted, not fetched.
pub const MAX_SHOWN_DESIGNS: usize = 60;
const MAX_IN_MEMORY_THUMBS: usize = MAX_SHOWN_DESIGNS * 2;
const MAX_CONCURRENT_FETCHES: usize = 4;
const MAX_CONSECUTIVE_FAILURES: u8 = 3;
const DAY: Duration = Duration::from_secs(24 * 60 * 60);
const LIST_MAX_AGE: Duration = Duration::from_secs(7 * 24 * 60 * 60);
/// A server's image URLs are signed for about 30 minutes.
const SERVER_CHAPTER_MAX_AGE: Duration = Duration::from_secs(20 * 60);
const CALENDAR_RETRY: Duration = Duration::from_secs(15 * 60);

#[derive(Clone)]
pub enum ThumbState {
    Loading,
    Ready(Arc<Image>),
    Unavailable,
    Offline,
}

/// Where a list the panel needs stands.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Loading {
    /// Nothing in flight and nothing wrong.
    Idle,
    InFlight,
    Failed(String),
}

pub struct Companion {
    feed: Option<Feed>,
    /// Bumped when the key or server changes; older results are dropped.
    generation: u64,
    /// Why the configured server isn't being used, for Settings.
    server_note: Option<String>,
    art_index: ArtIndex,
    companion: CompanionIndex,
    cache: Arc<ArtCache>,
    /// Calendar and lists from the feed, so relaunching costs nothing.
    lists: Cache,
    calendar_on: Option<NaiveDate>,
    calendar_tried: Option<Instant>,
    chapters: HashMap<ChapterRef, Loading>,
    loaded_at: HashMap<ChapterRef, Instant>,
    /// Chapters already reloaded once because an image URL had expired.
    reloaded: HashSet<ChapterRef>,
    videos: Loading,
    thumbs: HashMap<i64, ThumbState>,
    thumb_lru: VecDeque<i64>,
    chapter_failures: HashMap<ChapterRef, u8>,
    /// What the open Images panel is showing, so a finished load can fetch it.
    wanted: Option<(ChapterRef, Option<DailyPassage>)>,
    fetch_chapter: Option<ChapterRef>,
    /// Active background fetch tasks; dropping cancels in-flight chapter work.
    fetch_tasks: Vec<Task<()>>,
    /// Generation counter so results from a cancelled chapter batch are ignored.
    fetch_gen: u64,
}

impl Global for Companion {}

fn lists_dir() -> PathBuf {
    support_dir()
        .unwrap_or_else(std::env::temp_dir)
        .join("cache/companion")
}

impl Companion {
    /// An empty companion with the on-disk image cache. `sync` gives it a feed.
    pub fn load(cache_mb: u32) -> Self {
        let cache_dir =
            art_cache_dir().unwrap_or_else(|| std::env::temp_dir().join("BibleReader-art-cache"));
        let lists = Cache::new(lists_dir());
        lists.purge_expired();
        Self::with_dirs(cache_dir, lists, cache_mb)
    }

    /// Empty, keeping both caches under `dir`.
    #[cfg(test)]
    pub fn empty(dir: PathBuf, cache_mb: u32) -> Self {
        let lists = Cache::new(dir.join("lists"));
        Self::with_dirs(dir, lists, cache_mb)
    }

    fn with_dirs(cache_dir: PathBuf, lists: Cache, cache_mb: u32) -> Self {
        Self {
            feed: None,
            generation: 0,
            server_note: None,
            art_index: ArtIndex::default(),
            companion: CompanionIndex::default(),
            cache: Arc::new(ArtCache::open(cache_dir, cache_mb)),
            lists,
            calendar_on: None,
            calendar_tried: None,
            chapters: HashMap::new(),
            loaded_at: HashMap::new(),
            reloaded: HashSet::new(),
            videos: Loading::Idle,
            thumbs: HashMap::new(),
            thumb_lru: VecDeque::new(),
            chapter_failures: HashMap::new(),
            wanted: None,
            fetch_chapter: None,
            fetch_tasks: Vec::new(),
            fetch_gen: 0,
        }
    }

    /// Drop everything loaded and use `feed` from now on.
    fn set_feed(&mut self, feed: Option<Feed>) {
        self.cancel_fetches();
        self.generation += 1;
        self.feed = feed;
        self.art_index = ArtIndex::default();
        self.companion = CompanionIndex::default();
        self.calendar_on = None;
        self.calendar_tried = None;
        self.chapters.clear();
        self.loaded_at.clear();
        self.reloaded.clear();
        self.videos = Loading::Idle;
        self.thumbs.clear();
        self.thumb_lru.clear();
        self.chapter_failures.clear();
        // A catalog already on disk gives video counts without a request.
        if let Some(Feed::YouVersion(_)) = self.feed
            && let Some(videos) = self.cached_videos()
        {
            self.companion.set_catalog(videos);
        }
    }

    pub fn generation(&self) -> u64 {
        self.generation
    }

    pub fn uses_server(&self) -> bool {
        self.feed.as_ref().is_some_and(Feed::is_server)
    }

    pub fn server_note(&self) -> Option<&str> {
        self.server_note.as_deref()
    }

    pub fn has_art(&self) -> bool {
        self.feed.is_some() || !self.art_index.is_empty()
    }

    pub fn has_videos(&self) -> bool {
        self.feed.is_some() || self.companion.has_videos()
    }

    pub fn index(&self) -> &CompanionIndex {
        &self.companion
    }

    pub fn has_any(&self) -> bool {
        self.has_art() || self.has_videos() || self.companion.has_votd()
    }

    pub fn chapter_has_art(&self, chapter: ChapterRef) -> bool {
        self.chapter_art_count(chapter) > 0
    }

    /// Images known for `chapter`: counted if loaded, else the server's total.
    pub fn chapter_art_count(&self, chapter: ChapterRef) -> usize {
        if self.art_index.is_loaded(chapter) {
            self.art_index.chapter_count(chapter)
        } else {
            self.companion.art_hint(chapter)
        }
    }

    /// The cards for `chapter` (or just `focus`), and how many there are. Long
    /// lists are thinned evenly so every verse keeps some.
    pub fn shown_designs(
        &self,
        chapter: ChapterRef,
        focus: Option<DailyPassage>,
    ) -> (Vec<DesignMeta>, usize) {
        let all: Vec<&DesignMeta> = match focus {
            Some(passage) if passage.chapter_ref() == chapter => {
                self.art_index.exact_passage_designs(passage)
            }
            _ => self.art_index.chapter_designs(chapter).iter().collect(),
        };
        let total = all.len();
        if total <= MAX_SHOWN_DESIGNS {
            return (all.into_iter().cloned().collect(), total);
        }
        // Rank each design within its passage, then keep the lowest ranks.
        let mut seen: HashMap<(u16, u16), usize> = HashMap::new();
        let mut ranked: Vec<(usize, usize)> = all
            .iter()
            .enumerate()
            .map(|(ix, d)| {
                let rank = seen.entry((d.v_start, d.v_end)).or_insert(0);
                *rank += 1;
                (*rank, ix)
            })
            .collect();
        ranked.sort_unstable();
        let mut keep: Vec<usize> = ranked
            .into_iter()
            .take(MAX_SHOWN_DESIGNS)
            .map(|(_, ix)| ix)
            .collect();
        keep.sort_unstable();
        (keep.into_iter().map(|ix| all[ix].clone()).collect(), total)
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

    pub fn art_loading(&self, chapter: ChapterRef) -> Loading {
        self.chapters
            .get(&chapter)
            .cloned()
            .unwrap_or(Loading::Idle)
    }

    pub fn video_loading(&self, chapter: ChapterRef) -> Loading {
        if self.uses_server() {
            self.art_loading(chapter)
        } else {
            self.videos.clone()
        }
    }

    pub fn apply_calendar(&mut self, year: u32, calendar: Calendar) {
        self.companion
            .set_calendar(calendar.year.unwrap_or(year), &calendar.days);
        self.companion.set_hints(&calendar.art, &calendar.videos);
    }

    pub fn apply_server_chapter(&mut self, chapter: ChapterRef, data: ServerChapter) {
        self.companion
            .set_server_chapter(chapter, data.videos, data.trending);
        self.apply_images(chapter, data.art);
    }

    pub fn apply_images(&mut self, chapter: ChapterRef, designs: Vec<DesignMeta>) {
        self.art_index.set_chapter(chapter, designs);
        // Fresh URLs: let failed thumbnails try again.
        self.thumbs
            .retain(|_, v| matches!(v, ThumbState::Ready(_) | ThumbState::Loading));
    }

    pub fn apply_videos(&mut self, videos: Vec<CatalogVideo>) {
        self.companion.set_catalog(videos);
    }

    fn cached_videos(&self) -> Option<Vec<CatalogVideo>> {
        let pages = read_pages(&self.lists, "videos", LIST_MAX_AGE)?;
        feeds::youversion_videos(&pages).ok()
    }

    pub fn thumb_state(&self, design_id: i64) -> Option<&ThumbState> {
        self.thumbs.get(&design_id)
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
        self.lists.clear();
        self.thumbs.clear();
        self.thumb_lru.clear();
        self.chapter_failures.clear();
    }

    /// Cancel pending image fetches (changing chapters or closing the panel).
    pub fn cancel_fetches(&mut self) {
        self.reset_batch();
        self.wanted = None;
        self.fetch_chapter = None;
    }

    fn reset_batch(&mut self) {
        self.fetch_gen = self.fetch_gen.wrapping_add(1);
        self.fetch_tasks.clear();
        self.thumbs.retain(|_, v| !matches!(v, ThumbState::Loading));
    }

    pub fn reset_chapter_failures(&mut self, chapter: ChapterRef) {
        self.chapter_failures.remove(&chapter);
        // Clear offline states so reopening / retry tries again.
        self.thumbs.retain(|_, v| !matches!(v, ThumbState::Offline));
    }

    fn insert_thumb(&mut self, id: i64, state: ThumbState) {
        let is_ready = matches!(state, ThumbState::Ready(_));
        self.thumbs.insert(id, state);
        if is_ready {
            self.thumb_lru.retain(|k| *k != id);
            self.thumb_lru.push_back(id);
            while self.thumb_lru.len() > MAX_IN_MEMORY_THUMBS {
                if let Some(oldest) = self.thumb_lru.pop_front() {
                    self.thumbs.remove(&oldest);
                }
            }
        }
    }
}

// MARK: Configuration

/// Point the companion at the feed the current settings call for, and fetch
/// the calendar. Called at launch and when the key or server changes.
pub fn sync(cx: &mut App) {
    if cx.try_global::<Companion>().is_none() {
        return;
    }
    let settings = cx.global::<Settings>().clone();
    let key = crate::remote::app_key(&settings);
    let server = settings.youversion.server_url.trim().to_string();
    let mut note = None;
    let feed = (!key.is_empty()).then(|| {
        if server.is_empty() {
            return Feed::youversion(key.clone());
        }
        match server_base(&server) {
            Some(url) => Feed::server(key.clone(), &url).expect("checked"),
            None => {
                note = Some(
                    "The server address must start with https://, so content comes straight from YouVersion."
                        .to_string(),
                );
                Feed::youversion(key.clone())
            }
        }
    });
    cx.update_global::<Companion, _>(|c, _| {
        c.server_note = note;
        c.set_feed(feed);
    });
    refresh_calendar(cx);
}

/// The server refused the key (it isn't the server's own), so use YouVersion.
fn fall_back(cx: &mut App) {
    let key = crate::remote::app_key(cx.global::<Settings>());
    cx.update_global::<Companion, _>(|c, _| {
        c.server_note = Some(
            "The Bible API server didn't accept this key, so content comes straight from YouVersion."
                .to_string(),
        );
        c.set_feed(Some(Feed::youversion(key)));
    });
    refresh_calendar(cx);
}

fn describe(err: &Error, server: bool) -> String {
    if !server {
        return match err {
            Error::NotPermitted => "YouVersion hasn't licensed this to your app key.".into(),
            other => other.to_string(),
        };
    }
    match err {
        Error::Offline(_) => "Couldn't reach your Bible API server.".into(),
        Error::Status(code) => format!("Your Bible API server returned an error ({code})."),
        Error::RateLimited { .. } => "Your Bible API server is rate limiting. Try later.".into(),
        _ => "Your Bible API server sent an unexpected response.".into(),
    }
}

fn read_pages(lists: &Cache, key: &str, max_age: Duration) -> Option<Vec<String>> {
    serde_json::from_str(&lists.get_max_age(key, max_age)?).ok()
}

fn write_pages(lists: &Cache, key: &str, pages: &[String]) {
    if let Ok(json) = serde_json::to_string(pages) {
        let _ = lists.put(key, &json);
    }
}

// MARK: Calendar

/// Fetch the Verse of the Day calendar once a day (from disk when fresh).
pub fn refresh_calendar(cx: &mut App) {
    let today = chrono::Local::now().date_naive();
    let Some((feed, generation, lists)) = cx
        .try_global::<Companion>()
        .filter(|c| c.calendar_on != Some(today))
        .filter(|c| {
            c.calendar_tried
                .is_none_or(|at| at.elapsed() >= CALENDAR_RETRY)
        })
        .and_then(|c| Some((c.feed.clone()?, c.generation, c.lists.clone())))
    else {
        return;
    };
    cx.update_global::<Companion, _>(|c, _| c.calendar_tried = Some(Instant::now()));
    let server = feed.is_server();
    let cache_key = if server {
        format!("calendar:server:{}", today.year())
    } else {
        format!("calendar:youversion:{}", today.year())
    };
    let parse: fn(&str) -> anyhow::Result<Calendar> = if server {
        feeds::server_calendar
    } else {
        feeds::youversion_calendar
    };
    let task = cx.background_executor().spawn(async move {
        if let Some(body) = lists.get_max_age(&cache_key, DAY)
            && let Ok(calendar) = parse(&body)
        {
            return Ok(calendar);
        }
        let body = feed.calendar()?;
        let calendar = parse(&body).map_err(|e| Error::Invalid(e.to_string()))?;
        let _ = lists.put(&cache_key, &body);
        Ok(calendar)
    });
    cx.spawn(async move |cx| {
        let result: Result<Calendar, Error> = task.await;
        cx.update(|cx| {
            if cx.global::<Companion>().generation != generation {
                return;
            }
            match result {
                Ok(calendar) => {
                    cx.update_global::<Companion, _>(|c, _| {
                        c.calendar_on = Some(today);
                        c.apply_calendar(today.year() as u32, calendar);
                    });
                    crate::tray::refresh(cx);
                }
                Err(Error::NotPermitted) if server => fall_back(cx),
                // Retried by the tray's rollover watcher.
                Err(_) => {}
            }
        });
    })
    .detach();
}

// MARK: Chapters

/// The last verse number the bundled text has for `chapter`.
fn last_verse(cx: &App, chapter: ChapterRef) -> u16 {
    let translation = current_translation(cx);
    (1..=176u16)
        .rev()
        .find(|v| {
            translation
                .verse_text(VerseId::new(chapter.book, chapter.chapter, *v))
                .is_ok_and(|text| text.is_some())
        })
        .unwrap_or(1)
}

/// Load `chapter`'s art list (and, from a server, its videos) unless it is
/// already here. `force` skips what is cached, for retries.
pub fn load_chapter(chapter: ChapterRef, force: bool, cx: &mut App) {
    let Some((feed, generation, lists)) = cx.try_global::<Companion>().and_then(|c| {
        let feed = c.feed.clone()?;
        if c.art_loading(chapter) == Loading::InFlight {
            return None;
        }
        let stale = feed.is_server()
            && c.loaded_at
                .get(&chapter)
                .is_some_and(|at| at.elapsed() >= SERVER_CHAPTER_MAX_AGE);
        if c.art_index.is_loaded(chapter) && !stale && !force {
            return None;
        }
        Some((feed, c.generation, c.lists.clone()))
    }) else {
        return;
    };
    let code = chapter.book_info().code;
    let reference = format!("{code}.{}", chapter.chapter);
    let range = format!("{reference}.1-{}", last_verse(cx, chapter));
    cx.update_global::<Companion, _>(|c, _| {
        c.chapters.insert(chapter, Loading::InFlight);
    });
    let server = feed.is_server();
    let task = cx.background_executor().spawn(async move {
        let invalid = |e: anyhow::Error| Error::Invalid(e.to_string());
        if server {
            let body = feed.server_chapter(&reference)?;
            return feeds::server_chapter(chapter, &body).map_err(invalid);
        }
        let key = format!("images:{range}");
        let cached = (!force)
            .then(|| read_pages(&lists, &key, LIST_MAX_AGE))
            .flatten();
        let pages = match cached {
            Some(pages) => pages,
            None => {
                let pages = feed.images(&range)?;
                write_pages(&lists, &key, &pages);
                pages
            }
        };
        Ok(ServerChapter {
            art: feeds::youversion_images(chapter, &pages).map_err(invalid)?,
            ..ServerChapter::default()
        })
    });
    cx.spawn(async move |cx| {
        let result: Result<ServerChapter, Error> = task.await;
        cx.update(|cx| {
            if cx.global::<Companion>().generation != generation {
                return;
            }
            if server && matches!(result, Err(Error::NotPermitted)) {
                // The reader notices the new generation and loads again.
                fall_back(cx);
                return;
            }
            cx.update_global::<Companion, _>(|c, _| match result {
                Ok(data) => {
                    c.chapters.remove(&chapter);
                    c.loaded_at.insert(chapter, Instant::now());
                    if server {
                        c.apply_server_chapter(chapter, data);
                    } else {
                        c.apply_images(chapter, data.art);
                    }
                }
                Err(err) => {
                    c.chapters
                        .insert(chapter, Loading::Failed(describe(&err, server)));
                }
            });
            request_wanted(cx);
        });
    })
    .detach();
}

/// Load YouVersion's video catalog (a server sends videos with each chapter).
pub fn load_videos(force: bool, cx: &mut App) {
    let Some((feed, generation, lists)) = cx.try_global::<Companion>().and_then(|c| {
        let feed = c.feed.clone()?;
        let done = c.companion.has_catalog() && !force;
        (!feed.is_server() && !done && c.videos != Loading::InFlight)
            .then(|| (feed, c.generation, c.lists.clone()))
    }) else {
        return;
    };
    cx.update_global::<Companion, _>(|c, _| c.videos = Loading::InFlight);
    let task = cx.background_executor().spawn(async move {
        let pages = feed.videos()?;
        let videos = feeds::youversion_videos(&pages).map_err(|e| Error::Invalid(e.to_string()))?;
        write_pages(&lists, "videos", &pages);
        Ok::<_, Error>(videos)
    });
    cx.spawn(async move |cx| {
        let result = task.await;
        cx.update(|cx| {
            if cx.global::<Companion>().generation != generation {
                return;
            }
            cx.update_global::<Companion, _>(|c, _| match result {
                Ok(videos) => {
                    c.videos = Loading::Idle;
                    c.apply_videos(videos);
                }
                Err(err) => c.videos = Loading::Failed(describe(&err, false)),
            });
        });
    })
    .detach();
}

// MARK: Images

/// Show `chapter` (or just `focus`) in the Images panel: load its list if
/// needed and fetch the thumbnails, now or when the list arrives.
pub fn show_art(chapter: ChapterRef, focus: Option<DailyPassage>, cx: &mut App) {
    if cx.try_global::<Companion>().is_none() {
        return;
    }
    cx.update_global::<Companion, _>(|c, _| c.wanted = Some((chapter, focus)));
    load_chapter(chapter, false, cx);
    request_wanted(cx);
}

/// Fetch thumbnails for whatever the open Images panel is showing.
///
/// Obeys `Settings.verse_art.load_images`:
/// - `Never`: serves only fresh disk entries; no image requests.
/// - `OnOpen`: fetches up to 4 at a time via `ArtCache` (which honors
///   `Cache-Control` and ETag revalidation). Stops after 3 straight network
///   failures for a chapter.
fn request_wanted(cx: &mut App) {
    let Some((chapter, focus)) = cx.global::<Companion>().wanted else {
        return;
    };
    let load_mode = cx.global::<Settings>().verse_art.load_images;

    let (cache, generation, to_fetch) = cx.update_global::<Companion, _>(|c, _| {
        if c.fetch_chapter != Some(chapter) {
            c.reset_batch();
            c.fetch_chapter = Some(chapter);
        }
        let failures = c.chapter_failures.get(&chapter).copied().unwrap_or(0);
        let paused = failures >= MAX_CONSECUTIVE_FAILURES;

        let mut pending = Vec::new();
        for design in c.shown_designs(chapter, focus).0 {
            if c.thumbs.contains_key(&design.id) {
                continue;
            }
            // Instant hit from fresh disk cache even in offline mode.
            if let Some(bytes) = c.cache.read_fresh(cache_key(&design)) {
                c.insert_thumb(design.id, ThumbState::Ready(decode(bytes)));
                continue;
            }
            if load_mode == ImageLoadMode::Never || paused {
                continue;
            }
            c.thumbs.insert(design.id, ThumbState::Loading);
            pending.push(design);
        }
        (Arc::clone(&c.cache), c.fetch_gen, pending)
    });

    if to_fetch.is_empty() {
        return;
    }

    // Split work into at most MAX_CONCURRENT_FETCHES worker tasks.
    let worker_count = to_fetch.len().min(MAX_CONCURRENT_FETCHES);
    let mut buckets: Vec<Vec<DesignMeta>> = vec![Vec::new(); worker_count];
    for (ix, item) in to_fetch.into_iter().enumerate() {
        buckets[ix % worker_count].push(item);
    }

    let mut tasks = Vec::with_capacity(worker_count);
    for batch in buckets {
        let cache = Arc::clone(&cache);
        let task = cx.spawn(async move |cx| {
            for design in batch {
                let paused = cx.read_global::<Companion, _>(|c, _| {
                    c.fetch_gen != generation
                        || c.chapter_failures.get(&chapter).copied().unwrap_or(0)
                            >= MAX_CONSECUTIVE_FAILURES
                });
                if paused {
                    break;
                }

                let cache_bg = Arc::clone(&cache);
                let key = cache_key(&design);
                let url = design.url.clone();
                let result = cx
                    .background_spawn(async move { cache_bg.fetch(key, &url) })
                    .await;

                let expired = cx.update_global::<Companion, _>(|c, _| {
                    if c.fetch_gen != generation {
                        return false;
                    }
                    match result {
                        Ok(fetched) => {
                            c.chapter_failures.remove(&chapter);
                            c.insert_thumb(design.id, ThumbState::Ready(decode(fetched.bytes)));
                            false
                        }
                        Err(CdnError::Unavailable(_)) => {
                            c.insert_thumb(design.id, ThumbState::Unavailable);
                            c.reloaded.insert(chapter)
                        }
                        Err(CdnError::Network(_)) => {
                            let count = c.chapter_failures.entry(chapter).or_insert(0);
                            *count = count.saturating_add(1);
                            c.insert_thumb(design.id, ThumbState::Offline);
                            false
                        }
                    }
                });
                // The list held an expired URL: get a new one, once.
                if expired {
                    cx.update(|cx| load_chapter(chapter, true, cx));
                }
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

fn cache_key(design: &DesignMeta) -> ArtCacheKey {
    ArtCacheKey {
        design_id: design.id,
        width: design.size.width,
        height: design.size.height,
        size: ArtSize::Thumb,
    }
}

/// YouVersion serves JPEG, bible-api WebP.
fn decode(bytes: Vec<u8>) -> Arc<Image> {
    let format = if bytes.starts_with(b"RIFF") {
        ImageFormat::Webp
    } else if bytes.starts_with(b"\x89PNG") {
        ImageFormat::Png
    } else {
        ImageFormat::Jpeg
    };
    Arc::new(Image::from_bytes(format, bytes))
}

#[cfg(test)]
mod tests {
    use super::*;
    use core::prelude::v1::test;

    fn scratch(name: &str) -> PathBuf {
        std::env::temp_dir().join(format!("br-companion-{name}-{}", std::process::id()))
    }

    #[test]
    fn long_chapters_are_thinned_across_every_passage() {
        let chapter = ChapterRef::new(43, 1);
        let design = |id: i64, verse: u16| DesignMeta {
            id,
            book: 43,
            chapter: 1,
            v_start: verse,
            v_end: verse,
            size: bible_store::VariantSize {
                width: 1,
                height: 1,
            },
            url: String::new(),
            attribution: String::new(),
        };
        let mut companion = Companion::empty(scratch("thin"), 10);
        let mut designs: Vec<DesignMeta> = (0..100).map(|id| design(id, 1)).collect();
        designs.push(design(100, 2));
        companion.apply_images(chapter, designs);
        let (shown, total) = companion.shown_designs(chapter, None);
        assert_eq!((shown.len(), total), (MAX_SHOWN_DESIGNS, 101));
        assert!(shown.iter().any(|d| d.v_start == 2));
    }

    #[test]
    fn empty_until_something_is_known() {
        let companion = Companion::empty(scratch("empty"), 10);
        assert!(!companion.has_art() && !companion.has_videos() && !companion.has_any());
    }
}
