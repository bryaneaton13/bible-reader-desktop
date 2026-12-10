//! Menu bar item: verse of the day, continue reading, open, quit.

use std::time::Duration;

use bible_store::DailyPassage;
use chrono::{Local, NaiveDate, Timelike as _};
use gpui_kit::{App, BorrowAppContext as _, ClipboardItem, Global, MenuItem, NoAction, Task};
use gpui_tray::{Icon, Tray};

use crate::library::{Settings, current_translation, daily_passage_today};
use crate::{CopyVerseOfTheDay, OpenReader, OpenVerseOfTheDay, Quit};

struct TrayHandle {
    tray: Tray,
    last_date: NaiveDate,
    _rollover_task: Task<()>,
}

impl Global for TrayHandle {}

pub fn install(cx: &mut App) -> gpui_tray::Result<()> {
    let tray = Tray::builder()
        .icon(book_icon()?)
        .tooltip("Bible Reader")
        .menu(build_menu)
        .build(cx)?;
    let today = Local::now().date_naive();
    let rollover_task = spawn_rollover_watcher(cx);
    cx.set_global(TrayHandle {
        tray,
        last_date: today,
        _rollover_task: rollover_task,
    });
    Ok(())
}

/// Rebuild the menu after the reading position, translation, or calendar date changes.
pub fn refresh(cx: &mut App) {
    let today = Local::now().date_naive();
    let tray = if cx.try_global::<TrayHandle>().is_some() {
        Some(cx.update_global::<TrayHandle, _>(|handle, _| {
            handle.last_date = today;
            handle.tray.clone()
        }))
    } else {
        None
    };
    if let Some(tray) = tray {
        let _ = tray.refresh_menu(cx);
    }
}

/// Rebuild the menu bar item if the local calendar date rolled over while running.
pub fn refresh_if_date_changed(cx: &mut App) -> bool {
    let today = Local::now().date_naive();
    let changed = cx
        .try_global::<TrayHandle>()
        .is_some_and(|handle| handle.last_date != today);
    if changed {
        refresh(cx);
    }
    changed
}

/// Delay until the next date-rollover check: at most 60s so waking from sleep
/// across midnight refreshes promptly, and right after midnight when awake.
pub(crate) fn next_rollover_check_delay(hour: u32, min: u32, sec: u32) -> Duration {
    let elapsed = (hour * 3600 + min * 60 + sec).min(86_399);
    let until_midnight = (86_400 - elapsed) + 1;
    Duration::from_secs(u64::from(until_midnight.min(60)))
}

fn spawn_rollover_watcher(cx: &mut App) -> Task<()> {
    cx.spawn(async move |cx| {
        loop {
            let now = Local::now();
            let delay = next_rollover_check_delay(now.hour(), now.minute(), now.second());
            cx.background_executor().timer(delay).await;
            cx.update(|cx| {
                refresh_if_date_changed(cx);
                // Once a day, and again later if the last try failed.
                crate::companion::refresh_calendar(cx);
            });
        }
    })
}

pub fn format_daily_citation(text: &str, passage: DailyPassage, abbrev: &str) -> String {
    format!("“{text}” — {passage} ({abbrev})")
}

pub fn copy_verse_of_the_day(_: &CopyVerseOfTheDay, cx: &mut App) {
    refresh_if_date_changed(cx);
    let passage = daily_passage_today(cx);
    let translation = current_translation(cx);
    if let Some(text) = translation.daily_passage_text(passage) {
        let citation = format_daily_citation(&text, passage, &translation.info.abbrev);
        cx.write_to_clipboard(ClipboardItem::new_string(citation));
    }
}

fn truncate(text: &str, max: usize) -> String {
    if text.chars().count() <= max {
        return text.to_string();
    }
    let cut: String = text.chars().take(max).collect();
    let cut = cut.rsplit_once(' ').map_or(cut.as_str(), |(head, _)| head);
    format!("{cut}…")
}

fn wrap_menu_lines(text: &str) -> Vec<String> {
    let mut line = String::new();
    let mut lines = Vec::new();
    for word in text.split_whitespace() {
        if line.len() + word.len() > 48 && !line.is_empty() {
            lines.push(std::mem::take(&mut line));
        }
        if !line.is_empty() {
            line.push(' ');
        }
        line.push_str(word);
    }
    if !line.is_empty() {
        lines.push(line);
    }
    if lines.len() > 4 {
        lines.truncate(4);
        if let Some(last) = lines.last_mut() {
            *last = truncate(&format!("{last} …"), 50);
        }
    }
    lines
}

fn build_menu(cx: &mut App) -> Vec<MenuItem> {
    // Menu bar never fetches verse art; image loading waits until the user opens it.
    let passage = daily_passage_today(cx);
    let translation = current_translation(cx);
    let text = translation.daily_passage_text(passage).unwrap_or_default();
    let abbrev = translation.info.abbrev.clone();
    let continue_at = cx.global::<Settings>().chapter_ref();

    let mut items = vec![MenuItem::action("Verse of the Day", NoAction).disabled(true)];
    for l in wrap_menu_lines(&text) {
        items.push(MenuItem::action(format!("  {l}"), OpenVerseOfTheDay));
    }
    items.extend([
        MenuItem::action(format!("  — {passage} ({abbrev})"), OpenVerseOfTheDay),
        MenuItem::action("Copy Verse of the Day", CopyVerseOfTheDay),
        MenuItem::separator(),
        MenuItem::action(format!("Continue Reading: {continue_at}"), OpenReader),
        MenuItem::separator(),
        MenuItem::action("Open Bible Reader", OpenReader),
        MenuItem::action("Quit Bible Reader", Quit),
    ]);
    items
}

/// Closed Bible with a cross, outlined: 44px drawn as a 22pt @2x template
/// image (the vendored gpui-tray patch), so macOS tints it for the menu bar.
/// The book is 11x16pt with 1.5pt strokes on whole pixels so it stays crisp;
/// 4x4 supersampling only softens the rounded corners.
fn book_icon() -> gpui_tray::Result<Icon> {
    const SIZE: u32 = 44;
    const SS: u32 = 4;
    // Pixel coordinates: a rounded cover outline, a spine on the left, the page
    // edge along the bottom and a solid cross on the cover.
    fn inside(x: f32, y: f32) -> bool {
        const STROKE: f32 = 3.0;
        let (l, r, t, b, rad) = (11.0, 33.0, 6.0, 38.0, 4.5);
        let qx = (x - (l + r) / 2.0).abs() - ((r - l) / 2.0 - rad);
        let qy = (y - (t + b) / 2.0).abs() - ((b - t) / 2.0 - rad);
        let cover = qx.max(0.0).hypot(qy.max(0.0)) + qx.max(qy).min(0.0) - rad;
        if (-STROKE..=0.0).contains(&cover) {
            return true;
        }
        let spine = (16.0..19.0).contains(&x) && y < 32.0;
        let pages = (29.0..32.0).contains(&y) && x >= 16.0;
        let cross = ((23.0..26.0).contains(&x) && (12.0..26.0).contains(&y))
            || ((20.0..29.0).contains(&x) && (15.0..18.0).contains(&y));
        cover < 0.0 && (spine || pages || cross)
    }
    let mut rgba = vec![0_u8; (SIZE * SIZE * 4) as usize];
    for py in 0..SIZE {
        for px in 0..SIZE {
            let mut hits = 0;
            for sy in 0..SS {
                for sx in 0..SS {
                    let x = px as f32 + (sx as f32 + 0.5) / SS as f32;
                    let y = py as f32 + (sy as f32 + 0.5) / SS as f32;
                    hits += inside(x, y) as u32;
                }
            }
            let o = ((py * SIZE + px) * 4) as usize;
            let alpha = (hits * 255 / (SS * SS)) as u8;
            rgba[o..o + 4].copy_from_slice(&[255, 255, 255, alpha]);
        }
    }
    Icon::from_rgba(rgba, SIZE, SIZE)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rollover_check_delay_is_short_near_midnight_and_capped_at_one_minute() {
        assert_eq!(next_rollover_check_delay(12, 0, 0), Duration::from_secs(60));
        assert_eq!(
            next_rollover_check_delay(23, 59, 0),
            Duration::from_secs(60)
        );
        assert_eq!(
            next_rollover_check_delay(23, 59, 50),
            Duration::from_secs(11)
        );
        assert_eq!(
            next_rollover_check_delay(23, 59, 59),
            Duration::from_secs(2)
        );
    }

    #[test]
    fn daily_citation_formats_single_and_range_passages() {
        assert_eq!(
            format_daily_citation(
                "For God so loved the world.",
                DailyPassage::new(43, 3, 16, 16),
                "BSB"
            ),
            "“For God so loved the world.” — John 3:16 (BSB)"
        );
        assert_eq!(
            format_daily_citation(
                "Forget the former things. See, I am doing a new thing.",
                DailyPassage::new(23, 43, 18, 19),
                "BSB"
            ),
            "“Forget the former things. See, I am doing a new thing.” — Isaiah 43:18–19 (BSB)"
        );
    }

    #[test]
    fn wraps_long_passage_ranges_to_at_most_four_menu_lines() {
        let long = "word ".repeat(80);
        let lines = wrap_menu_lines(&long);
        assert_eq!(lines.len(), 4);
        assert!(lines[3].ends_with('…'));
    }
}
