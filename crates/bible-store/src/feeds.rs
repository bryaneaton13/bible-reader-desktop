//! Parsers for the two places companion data comes from: YouVersion's Platform
//! API and a bible-api server. Both are pure JSON-in, model-out.

use std::collections::HashMap;

use anyhow::Result;
use bible_core::{ChapterRef, book_by_code};
use serde::Deserialize;

use crate::art::{DesignMeta, VariantSize, stable_id};
use crate::companion::{CatalogVideo, ChapterVideos, DailyPassage, VideoEntry};

/// The year's calendar, plus per-chapter totals when the server sends them.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Calendar {
    pub year: Option<u32>,
    pub days: Vec<(u16, String)>,
    pub art: Vec<(ChapterRef, usize)>,
    pub videos: Vec<(ChapterRef, usize)>,
}

/// One chapter from bible-api.
#[derive(Debug, Default)]
pub struct ServerChapter {
    pub art: Vec<DesignMeta>,
    pub videos: ChapterVideos,
    pub trending: Vec<String>,
}

fn chapter_of(reference: &str) -> Option<ChapterRef> {
    let (code, chapter) = reference.split_once('.')?;
    let book = book_by_code(code)?;
    let chapter: u16 = chapter.parse().ok()?;
    (chapter > 0 && chapter <= book.chapters).then(|| ChapterRef::new(book.num, chapter))
}

/// `GET /api/v1/chapter-guide`.
pub fn server_calendar(json: &str) -> Result<Calendar> {
    #[derive(Deserialize)]
    struct Doc {
        #[serde(default)]
        art: HashMap<String, usize>,
        #[serde(default)]
        videos: HashMap<String, usize>,
        votd: Vec<Day>,
        #[serde(rename = "votdYear")]
        year: Option<u32>,
    }
    #[derive(Deserialize)]
    struct Day {
        day: u16,
        passage: String,
    }
    let doc: Doc = serde_json::from_str(json)?;
    let counts = |map: HashMap<String, usize>| {
        map.into_iter()
            .filter_map(|(reference, n)| Some((chapter_of(&reference)?, n)))
            .collect()
    };
    Ok(Calendar {
        year: doc.year,
        days: doc.votd.into_iter().map(|d| (d.day, d.passage)).collect(),
        art: counts(doc.art),
        videos: counts(doc.videos),
    })
}

/// `GET /v1/verse-of-the-days`. Image ids in it are private and ignored.
pub fn youversion_calendar(json: &str) -> Result<Calendar> {
    #[derive(Deserialize)]
    struct Doc {
        data: Vec<Day>,
    }
    #[derive(Deserialize)]
    struct Day {
        day: u16,
        passage_id: String,
    }
    let doc: Doc = serde_json::from_str(json)?;
    Ok(Calendar {
        days: doc
            .data
            .into_iter()
            .map(|d| (d.day, d.passage_id))
            .collect(),
        ..Calendar::default()
    })
}

/// `GET /api/v1/chapter-guide/<BOOK>.<CH>`.
pub fn server_chapter(chapter: ChapterRef, json: &str) -> Result<ServerChapter> {
    #[derive(Deserialize)]
    struct Doc {
        art: Art,
        videos: Videos,
        flags: Flags,
    }
    #[derive(Deserialize)]
    struct Art {
        groups: Vec<Group>,
    }
    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct Group {
        v_start: u16,
        v_end: u16,
        items: Vec<Item>,
    }
    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct Item {
        sha256: String,
        width: u32,
        height: u32,
        #[serde(default)]
        attribution: String,
        thumb_url: Option<String>,
    }
    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct Videos {
        primary: Vec<Video>,
        also_mentions: Vec<Video>,
        book_overviews: Vec<Video>,
    }
    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct Video {
        bible_com_id: u64,
        title: String,
        #[serde(default)]
        runtime: u32,
        #[serde(default)]
        playlists: Vec<String>,
    }
    #[derive(Deserialize)]
    struct Flags {
        #[serde(default)]
        trending: Vec<String>,
    }

    let doc: Doc = serde_json::from_str(json)?;
    let art = doc
        .art
        .groups
        .into_iter()
        .flat_map(|group| {
            let (v_start, v_end) = (group.v_start, group.v_end);
            group.items.into_iter().filter_map(move |item| {
                Some(DesignMeta {
                    id: stable_id(&["server", &item.sha256]),
                    book: chapter.book,
                    chapter: chapter.chapter,
                    v_start,
                    v_end,
                    size: VariantSize {
                        width: item.width,
                        height: item.height,
                    },
                    url: item.thumb_url?,
                    attribution: item.attribution,
                })
            })
        })
        .collect();
    let entries = |list: Vec<Video>| {
        list.into_iter()
            .map(|v| VideoEntry {
                bible_com_id: v.bible_com_id,
                title: v.title.trim().to_string(),
                runtime_secs: v.runtime,
                playlists: v.playlists,
            })
            .collect()
    };
    Ok(ServerChapter {
        art,
        videos: ChapterVideos {
            primary: entries(doc.videos.primary),
            also_mentions: entries(doc.videos.also_mentions),
            book_overviews: entries(doc.videos.book_overviews),
        },
        trending: doc.flags.trending,
    })
}

/// Pages of `GET /v1/images?passage_id=<BOOK>.<CH>.1-N`.
pub fn youversion_images(chapter: ChapterRef, pages: &[String]) -> Result<Vec<DesignMeta>> {
    #[derive(Deserialize)]
    struct Doc {
        #[serde(default)]
        data: Vec<Image>,
    }
    #[derive(Deserialize)]
    struct Image {
        image_url: String,
        passage_id: String,
        width: u32,
        height: u32,
        #[serde(default)]
        attribution: String,
    }
    // Ids and URLs rotate, so a design is named by passage, size and position.
    let mut seen: HashMap<(String, u32, u32), usize> = HashMap::new();
    let mut designs = Vec::new();
    for page in pages.iter().filter(|p| !p.trim().is_empty()) {
        let doc: Doc = serde_json::from_str(page)?;
        for image in doc.data {
            let Some(passage) = DailyPassage::parse_usfm(&image.passage_id) else {
                continue;
            };
            if passage.chapter_ref() != chapter {
                continue;
            }
            let n = seen
                .entry((image.passage_id.clone(), image.width, image.height))
                .and_modify(|n| *n += 1)
                .or_insert(0);
            let separator = if image.image_url.contains('?') {
                '&'
            } else {
                '?'
            };
            designs.push(DesignMeta {
                id: stable_id(&[
                    "youversion",
                    &image.passage_id,
                    &format!("{}x{}", image.width, image.height),
                    &n.to_string(),
                ]),
                book: chapter.book,
                chapter: chapter.chapter,
                v_start: passage.v_start,
                v_end: passage.v_end,
                size: VariantSize {
                    width: image.width,
                    height: image.height,
                },
                url: format!("{}{separator}size=thumb", image.image_url),
                attribution: image.attribution,
            });
        }
    }
    Ok(designs)
}

/// Pages of `GET /v1/videos`. The bible.com id is the end of `share_url`.
pub fn youversion_videos(pages: &[String]) -> Result<Vec<CatalogVideo>> {
    #[derive(Deserialize)]
    struct Doc {
        #[serde(default)]
        data: Vec<Video>,
    }
    #[derive(Deserialize)]
    struct Video {
        #[serde(default)]
        title: String,
        #[serde(default)]
        passage_ids: Vec<String>,
        runtime: Option<u32>,
        share_url: Option<String>,
    }
    let mut videos = Vec::new();
    for page in pages.iter().filter(|p| !p.trim().is_empty()) {
        let doc: Doc = serde_json::from_str(page)?;
        videos.extend(doc.data.into_iter().filter_map(|v| {
            let id = v.share_url.as_deref()?.trim_end_matches('/');
            Some(CatalogVideo {
                bible_com_id: id.rsplit('/').next()?.parse().ok()?,
                title: v.title,
                runtime_secs: v.runtime.unwrap_or(0),
                passage_ids: v.passage_ids,
            })
        }));
    }
    Ok(videos)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_the_server_calendar_and_counts() {
        let calendar = server_calendar(
            r#"{"art":{"JHN.1":3,"BAD.1":9},"videos":{"GEN.1":2},
                "votd":[{"day":101,"passage":"ISA.43.18-19"}],"votdYear":2026}"#,
        )
        .unwrap();
        assert_eq!(calendar.year, Some(2026));
        assert_eq!(calendar.days, vec![(101, "ISA.43.18-19".to_string())]);
        assert_eq!(calendar.art, vec![(ChapterRef::new(43, 1), 3)]);
        assert_eq!(calendar.videos, vec![(ChapterRef::new(1, 1), 2)]);
    }

    #[test]
    fn reads_the_youversion_calendar() {
        let calendar =
            youversion_calendar(r#"{"data":[{"day":2,"passage_id":"JHN.1.1","image_id":"x"}]}"#)
                .unwrap();
        assert_eq!(calendar.days, vec![(2, "JHN.1.1".to_string())]);
    }

    #[test]
    fn reads_a_server_chapter_and_skips_art_without_a_url() {
        let json = r#"{
          "art": {"groups": [{"vStart": 1, "vEnd": 2, "items": [
            {"sha256": "aa", "width": 1280, "height": 1280, "attribution": "© Synthetic", "thumbUrl": "https://bucket.test/a"},
            {"sha256": "bb", "width": 1280, "height": 1280}
          ]}]},
          "videos": {"primary": [{"bibleComId": 7, "title": " John 1 ", "runtime": 90, "playlists": ["Series"]}],
                     "alsoMentions": [], "bookOverviews": []},
          "flags": {"trending": ["john 1"]}
        }"#;
        let chapter = server_chapter(ChapterRef::new(43, 1), json).unwrap();
        assert_eq!(chapter.art.len(), 1);
        assert_eq!((chapter.art[0].v_start, chapter.art[0].v_end), (1, 2));
        assert_eq!(chapter.videos.primary[0].title, "John 1");
        assert_eq!(chapter.videos.primary[0].playlists, vec!["Series"]);
        assert_eq!(chapter.trending, vec!["john 1"]);
    }

    #[test]
    fn youversion_images_keep_their_ids_when_urls_rotate() {
        let page = |token: &str| {
            format!(
                r#"{{"data":[
                 {{"image_url":"https://cdn.test/{token}/a.jpg","passage_id":"JHN.1.1","width":1280,"height":1280}},
                 {{"image_url":"https://cdn.test/{token}/b.jpg","passage_id":"JHN.1.1","width":1280,"height":1280}},
                 {{"image_url":"https://cdn.test/{token}/c.jpg","passage_id":"JHN.2.1","width":1280,"height":1280}}
                ]}}"#
            )
        };
        let chapter = ChapterRef::new(43, 1);
        let first = youversion_images(chapter, &[page("one")]).unwrap();
        let second = youversion_images(chapter, &[page("two")]).unwrap();
        assert_eq!(first.len(), 2);
        assert_ne!(first[0].id, first[1].id);
        assert_eq!(first[0].id, second[0].id);
        assert!(first[0].url.ends_with("a.jpg?size=thumb"));
        assert!(
            youversion_images(chapter, &[String::new()])
                .unwrap()
                .is_empty()
        );
    }

    #[test]
    fn youversion_videos_take_the_bible_com_id_from_the_share_link() {
        let videos = youversion_videos(&[r#"{"data":[
            {"title":"One","passage_ids":["GEN.1"],"runtime":9,"share_url":"https://www.bible.com/en/videos/25439"},
            {"title":"No link","passage_ids":["GEN.1"]}
        ]}"#
            .to_string()])
        .unwrap();
        assert_eq!(videos.len(), 1);
        assert_eq!(videos[0].bible_com_id, 25439);
    }
}
