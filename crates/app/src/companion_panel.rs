//! Personal reading companion UI: inspector tabs (`Notes | Images | Watch`),
//! chapter header pills & quiet flags (VOTD / trending), Watch link-out tab,
//! and Images tab with zero-jump placeholders and lazy CDN fetch.
//!
//! Child module of `reader` so it can access `ReaderView`'s state.

use std::sync::Arc;

use bible_store::{DailyPassage, DesignMeta, VariantSize, VideoEntry};

use crate::companion::{Companion, ThumbState, color_from_rgb, request_thumbs};
use crate::library::{ImageLoadMode, InspectorTab};

use super::*;

impl ReaderView {
    /// Switch the right-hand inspector to `tab`, open it, and trigger lazy image
    /// fetches if switching to `Images`.
    pub(super) fn open_inspector_tab(
        &mut self,
        tab: InspectorTab,
        focus_verse: Option<u16>,
        cx: &mut Context<Self>,
    ) {
        self.inspector_open = true;
        self.inspector_tab = tab;
        self.art_focus_passage = None;
        if let Some(v) = focus_verse {
            self.art_focus_verse = Some(v);
        }
        cx.update_global::<Settings, _>(|s, _| {
            s.verse_art.last_inspector_tab = tab;
            s.save();
        });
        if tab == InspectorTab::Images {
            self.ensure_chapter_thumbs_requested(cx);
        } else {
            cx.update_global::<Companion, _>(|c, _| c.cancel_fetches());
        }
        cx.notify();
    }

    /// Open the Images inspector narrowed to library art for `passage` (exact match).
    /// Makes zero image requests when `passage` has no exact art or image loading is Never.
    pub(super) fn open_inspector_tab_for_passage(
        &mut self,
        passage: DailyPassage,
        cx: &mut Context<Self>,
    ) {
        self.inspector_open = true;
        self.inspector_tab = InspectorTab::Images;
        self.art_focus_passage = Some(passage);
        self.art_focus_verse = Some(passage.v_start);
        cx.update_global::<Companion, _>(|c, _| c.cancel_fetches());
        self.ensure_chapter_thumbs_requested(cx);
        cx.notify();
    }

    /// Close the inspector and cancel any in-flight thumbnail downloads.
    pub(super) fn close_inspector(&mut self, cx: &mut Context<Self>) {
        self.inspector_open = false;
        cx.update_global::<Companion, _>(|c, _| c.cancel_fetches());
        cx.notify();
    }

    /// Cancel pending thumbnail fetches on chapter change, and if the Images
    /// tab is currently open, queue thumbnails for the new chapter.
    pub(super) fn sync_companion_for_chapter(&mut self, cx: &mut Context<Self>) {
        let chapter = self.chapter();
        let target = self.target();
        cx.update_global::<Companion, _>(|c, _| {
            c.cancel_fetches();
            c.reset_chapter_failures(chapter);
        });
        if self
            .art_focus_passage
            .is_some_and(|p| p.chapter_ref() != chapter || target != Some(p.start_verse()))
        {
            self.art_focus_passage = None;
        }
        if self
            .target_range
            .is_some_and(|p| p.chapter_ref() != chapter || target != Some(p.start_verse()))
        {
            self.target_range = None;
        }
        self.art_focus_verse = self.art_focus_passage.map(|p| p.v_start);
        if self.inspector_open && self.inspector_tab == InspectorTab::Images {
            self.ensure_chapter_thumbs_requested(cx);
        }
    }

    /// Kick off lazy thumbnail fetches ONLY while the Images panel is open.
    pub(super) fn ensure_chapter_thumbs_requested(&self, cx: &mut Context<Self>) {
        if !self.inspector_open || self.inspector_tab != InspectorTab::Images {
            return;
        }
        let chapter = self.chapter();
        let companion = cx.global::<Companion>();
        let designs: Vec<DesignMeta> = match self.art_focus_passage {
            Some(passage) if passage.chapter_ref() == chapter => {
                companion.exact_passage_designs(passage)
            }
            _ => companion.chapter_designs(chapter).to_vec(),
        };
        let variants: Vec<(i64, VariantSize)> = designs
            .iter()
            .filter_map(|d| {
                let sz = self
                    .selected_variants
                    .get(&d.id)
                    .copied()
                    .or_else(|| d.preferred_thumb())?;
                Some((d.id, sz))
            })
            .collect();
        if !variants.is_empty() {
            request_thumbs(chapter, variants, cx);
        }
    }

    /// Quiet chapter header row under the big chapter number:
    /// clickable counts (`▣ N images`, `▶ M videos`) + quiet flags
    /// (`Verse of the day on 12 Jan`, `Trending this week`).
    /// Returns `None` when no personal companion data exists for this chapter.
    pub(super) fn render_chapter_companion_bar(
        &self,
        right: bool,
        chapter: ChapterRef,
        cx: &mut Context<Self>,
    ) -> Option<Div> {
        let companion = cx.global::<Companion>();
        if !companion.has_any() {
            return None;
        }
        let show_marks = cx.global::<Settings>().verse_art.show_marks;
        let art_count = if show_marks {
            companion.chapter_art_count(chapter)
        } else {
            0
        };
        let video_count = companion.chapter_video_count(chapter);
        let flags = companion.chapter_flags(chapter);

        if art_count == 0 && video_count == 0 && flags.is_empty() {
            return None;
        }

        let theme = cx.theme().clone();
        let mut row = div()
            .pt_2()
            .flex()
            .flex_wrap()
            .justify_center()
            .items_center()
            .gap_1p5();

        if art_count > 0 {
            let label = if art_count == 1 {
                "▣ 1 image".to_string()
            } else {
                format!("▣ {art_count} images")
            };
            row = row.child(
                Button::new(pane_id("chapter-art-pill", right))
                    .label(label)
                    .ghost()
                    .xsmall()
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.open_inspector_tab(InspectorTab::Images, None, cx);
                    })),
            );
        }

        if video_count > 0 {
            let label = if video_count == 1 {
                "▶ 1 video".to_string()
            } else {
                format!("▶ {video_count} videos")
            };
            row = row.child(
                Button::new(pane_id("chapter-watch-pill", right))
                    .label(label)
                    .ghost()
                    .xsmall()
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.open_inspector_tab(InspectorTab::Watch, None, cx);
                    })),
            );
        }

        for flag in flags.votd.iter().take(2) {
            row = row.child(
                div()
                    .px_2()
                    .py(px(2.))
                    .rounded_full()
                    .bg(theme.muted)
                    .text_xs()
                    .text_color(theme.muted_foreground)
                    .child(flag.label()),
            );
        }
        if flags.votd.len() > 2 {
            row = row.child(
                div()
                    .px_2()
                    .py(px(2.))
                    .rounded_full()
                    .bg(theme.muted)
                    .text_xs()
                    .text_color(theme.muted_foreground)
                    .child(format!("+{} VOTD days", flags.votd.len() - 2)),
            );
        }
        if flags.is_trending() {
            row = row.child(
                div()
                    .px_2()
                    .py(px(2.))
                    .rounded_full()
                    .bg(theme.accent)
                    .text_xs()
                    .text_color(theme.accent_foreground)
                    .child("Trending this week"),
            );
        }

        Some(row)
    }

    /// Inspector header: plain `NOTES · <abbrev>` when no personal data exists,
    /// or `Notes | Images | Watch` tabs when personal companion data is loaded.
    pub(super) fn render_inspector_header(
        &self,
        abbrev: &str,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let theme = cx.theme().clone();
        let companion = cx.global::<Companion>();
        let has_art = companion.has_art();
        let has_videos = companion.has_videos();
        let chapter = self.chapter();

        if !has_art && !has_videos {
            return div()
                .flex()
                .items_center()
                .justify_between()
                .pl_3()
                .pr_2()
                .py_1()
                .text_xs()
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(theme.muted_foreground)
                .border_b_1()
                .border_color(theme.border)
                .child(format!("NOTES · {abbrev}"))
                .child(
                    Button::new("close-notes")
                        .icon(IconName::Close)
                        .ghost()
                        .xsmall()
                        .tooltip("Close notes (⌥⌘N)")
                        .on_click(cx.listener(|this, _, _, cx| this.close_inspector(cx))),
                );
        }

        let art_n = companion.chapter_art_count(chapter);
        let vid_n = companion.chapter_video_count(chapter);
        let active = self.inspector_tab;

        let mut tabs = div().flex().items_center().gap_1();
        tabs = tabs.child(
            Button::new("inspector-tab-notes")
                .label("Notes")
                .ghost()
                .xsmall()
                .selected(active == InspectorTab::Notes)
                .on_click(cx.listener(|this, _, _, cx| {
                    this.open_inspector_tab(InspectorTab::Notes, None, cx);
                })),
        );
        if has_art {
            let label = if art_n > 0 {
                format!("Images ({art_n})")
            } else {
                "Images".into()
            };
            tabs = tabs.child(
                Button::new("inspector-tab-images")
                    .label(label)
                    .ghost()
                    .xsmall()
                    .selected(active == InspectorTab::Images)
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.open_inspector_tab(InspectorTab::Images, None, cx);
                    })),
            );
        }
        if has_videos {
            let label = if vid_n > 0 {
                format!("Watch ({vid_n})")
            } else {
                "Watch".into()
            };
            tabs = tabs.child(
                Button::new("inspector-tab-watch")
                    .label(label)
                    .ghost()
                    .xsmall()
                    .selected(active == InspectorTab::Watch)
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.open_inspector_tab(InspectorTab::Watch, None, cx);
                    })),
            );
        }

        div()
            .flex()
            .items_center()
            .justify_between()
            .pl_2()
            .pr_2()
            .py_1()
            .border_b_1()
            .border_color(theme.border)
            .child(tabs)
            .child(
                Button::new("close-notes")
                    .icon(IconName::Close)
                    .ghost()
                    .xsmall()
                    .tooltip("Close inspector (⌥⌘N)")
                    .on_click(cx.listener(|this, _, _, cx| this.close_inspector(cx))),
            )
    }

    /// `Images` tab body: one card per design grouped by verse, with fixed
    /// aspect-ratio placeholder colors, variant toggles, and lazy CDN thumbnails.
    pub(super) fn render_images_tab(&self, cx: &mut Context<Self>) -> Stateful<Div> {
        let theme = cx.theme().clone();
        let chapter = self.chapter();
        let load_mode = cx.global::<Settings>().verse_art.load_images;
        let companion = cx.global::<Companion>();
        let daily_focus = self
            .art_focus_passage
            .filter(|p| p.chapter_ref() == chapter);
        let chapter_total = companion.chapter_art_count(chapter);
        let designs: Vec<DesignMeta> = match daily_focus {
            Some(passage) => companion.exact_passage_designs(passage),
            None => companion.chapter_designs(chapter).to_vec(),
        };

        let mut list = div()
            .id("inspector-images")
            .flex()
            .flex_col()
            .gap_3()
            .overflow_y_scroll()
            .size_full()
            .p_3();

        if let Some(passage) = daily_focus {
            let mut banner = div()
                .flex()
                .items_center()
                .justify_between()
                .gap_2()
                .pb_2()
                .border_b_1()
                .border_color(theme.border)
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap_0p5()
                        .child(
                            div()
                                .text_xs()
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(theme.muted_foreground)
                                .child("VERSE OF THE DAY"),
                        )
                        .child(
                            div()
                                .text_sm()
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(theme.foreground)
                                .child(passage.label()),
                        ),
                );
            if chapter_total > designs.len() {
                banner = banner.child(
                    Button::new("show-all-chapter-art")
                        .label(format!("All {chapter_total}"))
                        .ghost()
                        .xsmall()
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.art_focus_passage = None;
                            this.ensure_chapter_thumbs_requested(cx);
                            cx.notify();
                        })),
                );
            }
            list = list.child(banner);
        }

        if designs.is_empty() {
            let empty_msg = match daily_focus {
                Some(passage) => format!("No library art for {passage}."),
                None => "No verse art for this chapter.".into(),
            };
            return list.child(
                div()
                    .text_sm()
                    .text_color(theme.muted_foreground)
                    .child(empty_msg),
            );
        }

        if load_mode == ImageLoadMode::Never {
            list = list.child(
                div()
                    .px_2()
                    .py_1()
                    .rounded_md()
                    .bg(theme.muted)
                    .text_xs()
                    .text_color(theme.muted_foreground)
                    .child("Image loading is set to Never (Settings ▸ Appearance)."),
            );
        }

        // Group designs by (v_start, v_end) preserving verse order.
        let mut groups: Vec<((u16, u16), Vec<DesignMeta>)> = Vec::new();
        for d in designs {
            let key = (d.v_start, d.v_end);
            if let Some(last) = groups.last_mut().filter(|(k, _)| *k == key) {
                last.1.push(d);
            } else {
                groups.push((key, vec![d]));
            }
        }

        let focused_verse = self
            .art_focus_verse
            .or_else(|| self.target().map(|v| v.verse()));

        for ((v_start, v_end), group_designs) in groups {
            let highlighted = focused_verse.is_some_and(|v| v_start <= v && v <= v_end);
            let verse_label = if v_start == v_end {
                format!("v. {v_start}")
            } else {
                format!("vv. {v_start}–{v_end}")
            };
            let snippet = current_translation(cx)
                .verse_text(VerseId::new(chapter.book, chapter.chapter, v_start))
                .ok()
                .flatten()
                .map(|t| truncate_snippet(&t, 44));
            let heading = match snippet {
                Some(s) => format!("{verse_label} · {s}"),
                None => verse_label,
            };

            let mut section = div()
                .flex()
                .flex_col()
                .gap_2()
                .when(highlighted, |d| {
                    d.p_1p5().rounded_md().bg(theme.accent.opacity(0.35))
                })
                .child(
                    div()
                        .id(("art-verse-head", v_start as usize * 1000 + v_end as usize))
                        .text_xs()
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(if highlighted {
                            theme.foreground
                        } else {
                            theme.muted_foreground
                        })
                        .cursor_pointer()
                        .hover(|d| d.text_color(theme.foreground))
                        .child(heading)
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.art_focus_verse = Some(v_start);
                            this.go_to(
                                chapter,
                                Some(VerseId::new(chapter.book, chapter.chapter, v_start)),
                                cx,
                            );
                        })),
                );

            for design in group_designs {
                section = section.child(self.render_design_card(&design, cx));
            }
            list = list.child(section);
        }

        list.child(
            div()
                .pt_2()
                .border_t_1()
                .border_color(theme.border)
                .text_xs()
                .text_color(theme.muted_foreground)
                .child("Verse art © YouVersion · personal build"),
        )
    }

    fn render_design_card(&self, design: &DesignMeta, cx: &mut Context<Self>) -> Div {
        let theme = cx.theme().clone();
        let active_variant = self
            .selected_variants
            .get(&design.id)
            .copied()
            .or_else(|| design.preferred_thumb())
            .unwrap_or(VariantSize {
                width: 1280,
                height: 1280,
            });
        // Fixed height from aspect ratio (panel inner width ~248pt) -> zero layout jump.
        let card_w = 248.0_f32;
        let card_h = (card_w / active_variant.aspect_ratio()).clamp(140.0, 360.0);
        let placeholder_bg = color_from_rgb(design.color);

        let state = cx
            .global::<Companion>()
            .thumb_state(design.id, active_variant)
            .cloned();

        let image_box: AnyElement = match state {
            Some(ThumbState::Ready(image)) => div()
                .w_full()
                .h(px(card_h))
                .rounded_md()
                .overflow_hidden()
                .bg(placeholder_bg)
                .child(
                    img(Arc::clone(&image))
                        .size_full()
                        .object_fit(ObjectFit::Cover),
                )
                .into_any_element(),
            Some(ThumbState::Unavailable) => div()
                .w_full()
                .h(px(card_h))
                .rounded_md()
                .overflow_hidden()
                .bg(placeholder_bg)
                .flex()
                .items_center()
                .justify_center()
                .p_3()
                .child(
                    div()
                        .px_2()
                        .py_1()
                        .rounded_sm()
                        .bg(gpui_kit::black().opacity(0.55))
                        .text_xs()
                        .text_color(gpui_kit::white())
                        .child("Image unavailable"),
                )
                .into_any_element(),
            Some(ThumbState::Offline) => {
                let chapter = design.chapter_ref();
                div()
                    .id(("art-retry", design.id as usize))
                    .w_full()
                    .h(px(card_h))
                    .rounded_md()
                    .overflow_hidden()
                    .bg(placeholder_bg)
                    .flex()
                    .items_center()
                    .justify_center()
                    .cursor_pointer()
                    .child(
                        div()
                            .px_2()
                            .py_1()
                            .rounded_sm()
                            .bg(gpui_kit::black().opacity(0.55))
                            .text_xs()
                            .text_color(gpui_kit::white())
                            .child("Offline · Click to retry"),
                    )
                    .on_click(cx.listener(move |this, _, _, cx| {
                        cx.update_global::<Companion, _>(|c, _| c.reset_chapter_failures(chapter));
                        this.ensure_chapter_thumbs_requested(cx);
                        cx.notify();
                    }))
                    .into_any_element()
            }
            Some(ThumbState::Loading) | None => div()
                .w_full()
                .h(px(card_h))
                .rounded_md()
                .overflow_hidden()
                .bg(placeholder_bg)
                .into_any_element(),
        };

        let mut footer = div()
            .flex()
            .items_center()
            .justify_between()
            .gap_1()
            .pt_1()
            .text_xs()
            .text_color(theme.muted_foreground)
            .child(design.attribution.clone());

        if design.variants.len() > 1 {
            let design_id = design.id;
            let variants = design.variants.clone();
            let cur_ix = variants
                .iter()
                .position(|v| *v == active_variant)
                .unwrap_or(0);
            let next_variant = variants[(cur_ix + 1) % variants.len()];
            footer = footer.child(
                Button::new(("variant-toggle", design.id as usize))
                    .label(active_variant.chip_label())
                    .ghost()
                    .xsmall()
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.selected_variants.insert(design_id, next_variant);
                        this.ensure_chapter_thumbs_requested(cx);
                        cx.notify();
                    })),
            );
        }

        div()
            .flex()
            .flex_col()
            .p_1p5()
            .rounded_md()
            .border_1()
            .border_color(theme.border)
            .bg(theme.background)
            .child(image_box)
            .child(footer)
    }

    /// `Watch` tab body: primary chapter videos first, then theme videos under
    /// `"Also mentions this chapter"`, then book overviews. Click opens bible.com.
    pub(super) fn render_watch_tab(&self, cx: &mut Context<Self>) -> Stateful<Div> {
        let theme = cx.theme().clone();
        let chapter = self.chapter();
        let videos = cx.global::<Companion>().chapter_videos(chapter);

        let mut list = div()
            .id("inspector-watch")
            .flex()
            .flex_col()
            .gap_2()
            .overflow_y_scroll()
            .size_full()
            .p_3();

        if videos.is_empty() {
            return list.child(
                div()
                    .text_sm()
                    .text_color(theme.muted_foreground)
                    .child("No videos tagged to this chapter."),
            );
        }

        if !videos.primary.is_empty() {
            list = list.child(
                div()
                    .text_xs()
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(theme.muted_foreground)
                    .child("ABOUT THIS CHAPTER"),
            );
            for video in &videos.primary {
                list = list.child(self.render_video_row("primary", video, cx));
            }
        }

        if !videos.also_mentions.is_empty() {
            list = list.child(
                div()
                    .when(!videos.primary.is_empty(), |d| d.pt_2())
                    .text_xs()
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(theme.muted_foreground)
                    .child("ALSO MENTIONS THIS CHAPTER"),
            );
            for video in &videos.also_mentions {
                list = list.child(self.render_video_row("also", video, cx));
            }
        }

        if !videos.book_overviews.is_empty() {
            list = list.child(
                div()
                    .when(
                        !videos.primary.is_empty() || !videos.also_mentions.is_empty(),
                        |d| d.pt_2(),
                    )
                    .text_xs()
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(theme.muted_foreground)
                    .child(format!(
                        "{} BOOK OVERVIEWS",
                        chapter.book_info().name.to_uppercase()
                    )),
            );
            for video in &videos.book_overviews {
                list = list.child(self.render_video_row("book", video, cx));
            }
        }

        list
    }

    fn render_video_row(
        &self,
        section: &'static str,
        video: &VideoEntry,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let theme = cx.theme().clone();
        let url = video.watch_url();
        let subtitle = match video.playlists.first() {
            Some(pl) => format!("{pl} · bible.com ↗"),
            None => "Watch on bible.com ↗".into(),
        };

        div()
            .id((section, video.bible_com_id as usize))
            .p_2()
            .rounded_md()
            .border_1()
            .border_color(theme.border)
            .bg(theme.background)
            .cursor_pointer()
            .hover(|d| d.bg(theme.muted))
            .flex()
            .flex_col()
            .gap_0p5()
            .child(
                div()
                    .flex()
                    .items_start()
                    .justify_between()
                    .gap_2()
                    .child(
                        div()
                            .text_sm()
                            .font_weight(FontWeight::MEDIUM)
                            .child(video.title.clone()),
                    )
                    .when(video.runtime_secs > 0, |d| {
                        d.child(
                            div()
                                .text_xs()
                                .flex_shrink_0()
                                .text_color(theme.muted_foreground)
                                .child(video.formatted_runtime()),
                        )
                    }),
            )
            .child(
                div()
                    .text_xs()
                    .text_color(theme.muted_foreground)
                    .child(subtitle),
            )
            .on_click(move |_, _, cx| cx.open_url(&url))
    }
}

fn truncate_snippet(text: &str, max_chars: usize) -> String {
    let clean = text.trim();
    if clean.chars().count() <= max_chars {
        return clean.to_string();
    }
    let mut s: String = clean.chars().take(max_chars).collect();
    if let Some(pos) = s.rfind(' ')
        && pos > max_chars / 2
    {
        s.truncate(pos);
    }
    s.push('…');
    s
}
