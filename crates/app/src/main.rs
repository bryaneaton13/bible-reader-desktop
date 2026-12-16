mod app_icon;
mod appearance;
mod chapter_view;
mod companion;
mod fonts;
mod keymap;
mod library;
mod palette;
mod reader;
mod remote;
mod saved;
mod selectable;
mod settings_window;
mod shortcuts_window;
mod sources_page;
mod suggestions;
mod tabs;
mod translation_picker;
mod tray;

use bible_store::DailyPassage;
use gpui_kit::base::Root;
use gpui_kit::component::TitleBar;
use gpui_kit::*;

use crate::library::{
    ColorMode, DarkTheme, FontPairing, Library, LightTheme, Settings, daily_passage_today, data_dir,
};
use crate::reader::ReaderView;

actions!(
    bible_reader,
    [
        Quit,
        CloseWindow,
        OpenReader,
        OpenVerseOfTheDay,
        CopyVerseOfTheDay,
        CopyVerse,
        CopyChapter,
        NextChapter,
        PrevChapter,
        GoBack,
        GoForward,
        OpenPalette,
        OpenCommands,
        ClosePalette,
        NewTab,
        CloseTab,
        ReopenClosedTab,
        NextTab,
        PrevTab,
        IncreaseFont,
        DecreaseFont,
        ResetFont,
        IncreaseLineSpacing,
        DecreaseLineSpacing,
        ResetLineSpacing,
        ToggleSidebar,
        ToggleInspector,
        ToggleRedLetter,
        ToggleVerseNumbers,
        ToggleDark,
        OpenSettings,
        OpenShortcuts,
        FocusSidebar,
        FocusReader,
        OpenInNewTab,
        OpenInSplit,
        CloseSearch,
        ToggleSplit,
        ClosePane,
        FocusLeftPane,
        FocusRightPane,
        SidebarLeft,
        SidebarRight,
        SidebarUp,
        SidebarDown,
        SidebarPrevBook,
        SidebarNextBook,
        SidebarOpen,
        SaveSelection,
        ClearSelection,
        ShowSaved,
        ExportSaved,
        CopySavedMarkdown,
    ]
);

/// Switch to the translation at this position in the toolbar (⌘1, ⌘2, …).
#[derive(Clone, PartialEq, Debug, Action)]
#[action(namespace = bible_reader, no_json)]
pub struct SelectTranslation {
    pub index: usize,
}

/// Set light / dark / match-system mode.
#[derive(Clone, PartialEq, Debug, Action)]
#[action(namespace = bible_reader, no_json)]
pub struct SetColorMode {
    pub mode: ColorMode,
}

/// Set the light-mode paper theme.
#[derive(Clone, PartialEq, Debug, Action)]
#[action(namespace = bible_reader, no_json)]
pub struct SetLightTheme {
    pub theme: LightTheme,
}

/// Set the dark-mode paper theme.
#[derive(Clone, PartialEq, Debug, Action)]
#[action(namespace = bible_reader, no_json)]
pub struct SetDarkTheme {
    pub theme: DarkTheme,
}

/// Pick the title / body typeface pairing.
#[derive(Clone, PartialEq, Debug, Action)]
#[action(namespace = bible_reader, no_json)]
pub struct SetFontPairing {
    pub pairing: FontPairing,
}

/// The main window, if open. Closing it leaves the app running in the menu bar.
struct MainWindow(Option<WindowHandle<Root>>, Option<Entity<ReaderView>>);

impl Global for MainWindow {}

fn main() {
    let library = match Library::load(&data_dir()) {
        Ok(library) => library,
        Err(err) => {
            eprintln!("error: {err:#}");
            std::process::exit(1);
        }
    };

    let app = gpui_kit::application()
        .with_assets(gpui_kit::assets::Assets)
        .with_quit_mode(QuitMode::Explicit);
    // The sign-in redirect (`youversionauth://callback?...`) arrives here, on
    // the main thread but with no `App`; pass it on to the app below.
    let (url_tx, url_rx) = async_channel::unbounded::<Vec<String>>();
    app.on_open_urls(move |urls| {
        let _ = url_tx.try_send(urls);
    });
    app.run(move |cx| {
        gpui_kit::init(cx);
        fonts::register(cx);
        cx.set_global(library);
        let settings = Settings::load();
        let art_cache_mb = settings.verse_art.cache_mb;
        cx.set_global(settings);
        cx.set_global(companion::Companion::load(art_cache_mb));
        cx.set_global(saved::Saved::load());
        remote::init(cx);
        companion::sync(cx);
        cx.spawn(async move |cx| {
            while let Ok(urls) = url_rx.recv().await {
                cx.update(|cx| remote::handle_urls(urls, cx));
            }
        })
        .detach();
        cx.set_global(MainWindow(None, None));
        cx.set_global(settings_window::SettingsWindow(None));
        cx.set_global(shortcuts_window::ShortcutsWindow(None));

        bind_keys(cx);
        cx.on_action(|_: &Quit, cx| cx.quit());
        cx.on_action(|_: &OpenReader, cx| open_reader(None, cx));
        cx.on_action(|_: &OpenSettings, cx| settings_window::open(cx));
        cx.on_action(|_: &OpenShortcuts, cx| shortcuts_window::open(cx));
        cx.on_action(|_: &OpenVerseOfTheDay, cx| {
            tray::refresh_if_date_changed(cx);
            open_reader(Some(daily_passage_today(cx)), cx);
        });
        cx.on_action(tray::copy_verse_of_the_day);
        cx.on_action(|action: &SetColorMode, cx| set_color_mode(action.mode, cx));
        // The palette and View menu list every theme. Picking one for the other mode also
        // switches to that mode, so the window shows the choice.
        cx.on_action(|action: &SetLightTheme, cx| {
            set_light_theme(action.theme, cx);
            if gpui_kit::component::Theme::global(cx).mode.is_dark() {
                set_color_mode(ColorMode::Light, cx);
            }
        });
        cx.on_action(|action: &SetDarkTheme, cx| {
            set_dark_theme(action.theme, cx);
            if !gpui_kit::component::Theme::global(cx).mode.is_dark() {
                set_color_mode(ColorMode::Dark, cx);
            }
        });
        cx.on_action(|action: &SetFontPairing, cx| {
            cx.update_global::<Settings, _>(|s, _| {
                s.font_pairing = action.pairing;
                s.save();
            });
        });
        cx.on_action(|_: &ToggleDark, cx| {
            let dark = gpui_kit::component::Theme::global(cx).mode.is_dark();
            set_color_mode(
                if dark {
                    ColorMode::Light
                } else {
                    ColorMode::Dark
                },
                cx,
            );
        });
        cx.set_menus([
            Menu::new("Bible Reader").items([
                MenuItem::action("Settings…", OpenSettings),
                MenuItem::separator(),
                MenuItem::action("Copy Verse of the Day", CopyVerseOfTheDay),
                MenuItem::separator(),
                MenuItem::action("Quit Bible Reader", Quit),
            ]),
            Menu::new("File").items([
                MenuItem::action("New Tab", NewTab),
                MenuItem::action("Reopen Closed Tab", ReopenClosedTab),
                MenuItem::separator(),
                MenuItem::action("Export Saved Verses…", ExportSaved),
                MenuItem::separator(),
                MenuItem::action("Close Tab", CloseTab),
                MenuItem::action("Close Window", CloseWindow),
            ]),
            Menu::new("Edit").items([
                MenuItem::action("Copy", gpui_kit::base::input::Copy),
                MenuItem::action("Copy Verse with Citation", CopyVerse),
                MenuItem::action("Copy Chapter", CopyChapter),
                MenuItem::separator(),
                MenuItem::action("Highlight Selected Verses", SaveSelection),
            ]),
            Menu::new("Go").items([
                MenuItem::action("Go to Passage or Search…", OpenPalette),
                MenuItem::action("Commands…", OpenCommands),
                MenuItem::action(
                    "Search Results…",
                    palette::OpenSearchPage {
                        query: String::new(),
                    },
                ),
                MenuItem::action("Saved Verses", ShowSaved),
                MenuItem::action("Verse of the Day", OpenVerseOfTheDay),
                MenuItem::separator(),
                MenuItem::action("Next Chapter", NextChapter),
                MenuItem::action("Previous Chapter", PrevChapter),
                MenuItem::separator(),
                MenuItem::action("Back", GoBack),
                MenuItem::action("Forward", GoForward),
            ]),
            Menu::new("View").items([
                MenuItem::action("Toggle Sidebar", ToggleSidebar),
                MenuItem::action("Focus Sidebar", FocusSidebar),
                MenuItem::separator(),
                MenuItem::action("Split Right / Unsplit", ToggleSplit),
                MenuItem::action("Close Pane", ClosePane),
                MenuItem::action("Focus Left Pane", FocusLeftPane),
                MenuItem::action("Focus Right Pane", FocusRightPane),
                MenuItem::separator(),
                MenuItem::action("Toggle Notes", ToggleInspector),
                MenuItem::action("Toggle Red Letter", ToggleRedLetter),
                MenuItem::action("Toggle Verse Numbers", ToggleVerseNumbers),
                MenuItem::action("Toggle Dark Mode", ToggleDark),
                MenuItem::submenu(
                    Menu::new("Mode").items(
                        ColorMode::ALL
                            .map(|mode| MenuItem::action(mode.label(), SetColorMode { mode })),
                    ),
                ),
                MenuItem::submenu(
                    Menu::new("Light Theme").items(
                        LightTheme::ALL
                            .map(|theme| MenuItem::action(theme.label(), SetLightTheme { theme })),
                    ),
                ),
                MenuItem::submenu(
                    Menu::new("Dark Theme").items(
                        DarkTheme::ALL
                            .map(|theme| MenuItem::action(theme.label(), SetDarkTheme { theme })),
                    ),
                ),
                MenuItem::separator(),
                MenuItem::action("Larger Text", IncreaseFont),
                MenuItem::action("Smaller Text", DecreaseFont),
                MenuItem::action("Actual Size", ResetFont),
            ]),
            Menu::new("Window").items([
                MenuItem::action("Show Next Tab", NextTab),
                MenuItem::action("Show Previous Tab", PrevTab),
            ]),
            Menu::new("Help").items([MenuItem::action("Keyboard Shortcuts", OpenShortcuts)]),
        ]);

        if let Err(err) = tray::install(cx) {
            eprintln!("warning: menu bar item unavailable: {err}");
        }
        open_reader(None, cx);
        #[cfg(feature = "screenshot")]
        screenshot::run_if_requested(cx);
    });
}

/// Dev-only: drive the UI from env vars and save an offscreen render.
///
/// BIBLE_READER_SCREENSHOT=out.png   where to write the PNG (required)
/// BIBLE_READER_GOTO="ps 23"         passage to open first
/// BIBLE_READER_ACTIONS="palette:love one another,notes,dark"
/// BIBLE_READER_SCREENSHOT_WINDOW=settings|appearance|sources|shortcuts   capture that window instead
#[cfg(feature = "screenshot")]
mod screenshot {
    use std::time::Duration;

    use super::*;

    pub fn run_if_requested(cx: &mut App) {
        let Ok(out) = std::env::var("BIBLE_READER_SCREENSHOT") else {
            return;
        };
        let Some((window, view)) = cx
            .global::<MainWindow>()
            .0
            .zip(cx.global::<MainWindow>().1.clone())
        else {
            return;
        };
        if let Some(r) = std::env::var("BIBLE_READER_GOTO")
            .ok()
            .and_then(|s| bible_core::parse_reference(&s))
        {
            view.update(cx, |reader, cx| {
                reader.go_to(r.chapter_ref(), r.first_verse(), cx)
            });
        }
        let actions = std::env::var("BIBLE_READER_ACTIONS").unwrap_or_default();
        // Apply before the first frame: a window that isn't key may not
        // repaint again before the capture.
        let _ = window.update(cx, |_, window, cx| {
            for action in actions.split(',').filter(|a| !a.is_empty()) {
                view.update(cx, |reader, cx| reader.debug_action(action, window, cx));
            }
        });
        // BIBLE_READER_SCREENSHOT_WINDOW=settings captures the Settings window.
        let target = match std::env::var("BIBLE_READER_SCREENSHOT_WINDOW").as_deref() {
            Ok("settings") => {
                settings_window::open(cx);
                cx.global::<settings_window::SettingsWindow>()
                    .0
                    .unwrap_or(window)
            }
            Ok("appearance") => {
                settings_window::open_appearance(cx);
                cx.global::<settings_window::SettingsWindow>()
                    .0
                    .unwrap_or(window)
            }
            Ok("sources") => {
                settings_window::open_sources(cx);
                cx.global::<settings_window::SettingsWindow>()
                    .0
                    .unwrap_or(window)
            }
            Ok("shortcuts") => {
                shortcuts_window::open(cx);
                cx.global::<shortcuts_window::ShortcutsWindow>()
                    .0
                    .unwrap_or(window)
            }
            _ => window,
        };
        cx.spawn(async move |cx| {
            cx.background_executor()
                .timer(Duration::from_millis(1500))
                .await;
            let result = target.update(cx, |_, window, _| window.render_to_image());
            match result {
                Ok(Ok(image)) => match image.save(&out) {
                    Ok(()) => eprintln!("saved {out}"),
                    Err(err) => eprintln!("error saving {out}: {err}"),
                },
                Ok(Err(err)) | Err(err) => eprintln!("error rendering: {err:#}"),
            }
            cx.update(|cx| cx.quit());
        })
        .detach();
    }
}

pub(crate) fn bind_keys(cx: &mut App) {
    keymap::bind(cx);
    cx.on_action(|_: &CloseWindow, cx| {
        if let Some(window) = cx.global::<MainWindow>().0 {
            let _ = window.update(cx, |_, window, _| window.remove_window());
        }
    });
}

/// Focus the existing window or open a new one, optionally opening today's daily verse.
fn open_reader(daily: Option<DailyPassage>, cx: &mut App) {
    cx.activate(true);
    let existing = cx.global::<MainWindow>();
    if let (Some(window), Some(view)) = (existing.0, existing.1.clone())
        && window
            .update(cx, |_, window, _| window.activate_window())
            .is_ok()
    {
        if let Some(passage) = daily {
            view.update(cx, |reader, cx| reader.open_daily_verse(passage, cx));
        }
        return;
    }

    let options = WindowOptions {
        window_bounds: Some(WindowBounds::centered(size(px(1100.), px(820.)), cx)),
        titlebar: Some(TitlebarOptions {
            title: Some("Bible Reader".into()),
            // Vertically centered in the 44px toolbar, which doubles as the title bar.
            traffic_light_position: Some(point(px(16.), px(15.))),
            ..TitleBar::title_bar_options()
        }),
        window_min_size: Some(size(px(620.), px(400.))),
        ..TitleBar::window_options()
    };
    let opened = gpui_kit::open_window(options, cx, |window, cx| {
        appearance::reapply(window, cx);
        cx.new(|cx| ReaderView::new(window, cx))
    });
    match opened {
        Ok((handle, view)) => {
            if let Some(passage) = daily {
                view.update(cx, |reader, cx| reader.open_daily_verse(passage, cx));
            }
            cx.set_global(MainWindow(handle.downcast::<Root>(), Some(view)));
            // First launch: ask for light and dark paper themes in Settings.
            // Skip under the screenshot feature so scripted captures stay clean.
            #[cfg(not(feature = "screenshot"))]
            if !cx.global::<Settings>().appearance_setup_done {
                // Mark it done now so the chooser shows once, even if the
                // user keeps the defaults.
                cx.update_global::<Settings, _>(|s, _| {
                    s.appearance_setup_done = true;
                    s.save();
                });
                settings_window::open_appearance(cx);
            }
        }
        Err(err) => eprintln!("error: failed to open window: {err:#}"),
    }
}

/// Apply a flat appearance preset (screenshot steps).
#[cfg(feature = "screenshot")]
pub(crate) fn set_appearance(appearance: library::Appearance, cx: &mut App) {
    cx.update_global::<Settings, _>(|s, _| {
        appearance.apply_preset(s);
        s.appearance_setup_done = true;
        s.save();
    });
    appearance::apply_from_settings(None, cx);
}

pub(crate) fn set_color_mode(mode: ColorMode, cx: &mut App) {
    cx.update_global::<Settings, _>(|s, _| {
        s.color_mode = mode;
        s.appearance_setup_done = true;
        s.save();
    });
    appearance::apply_from_settings(None, cx);
}

pub(crate) fn set_light_theme(theme: LightTheme, cx: &mut App) {
    cx.update_global::<Settings, _>(|s, _| {
        s.light_theme = theme;
        s.appearance_setup_done = true;
        s.save();
    });
    appearance::apply_from_settings(None, cx);
}

pub(crate) fn set_dark_theme(theme: DarkTheme, cx: &mut App) {
    cx.update_global::<Settings, _>(|s, _| {
        s.dark_theme = theme;
        s.appearance_setup_done = true;
        s.save();
    });
    appearance::apply_from_settings(None, cx);
}
