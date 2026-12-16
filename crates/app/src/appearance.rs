//! Applies reading mode + theme to gpui-kit's global `Theme`.
//!
//! Mode is light / dark / system. Themes (white, sepia, night) live inside a
//! mode. Custom palettes such as sepia must land in one refresh so the stock
//! light theme does not flash first.

use std::rc::Rc;

use gpui_kit::component::{Theme, ThemeMode, ThemeTokens};
use gpui_kit::{App, Hsla, Window, WindowAppearance, rgb};

use crate::library::{DarkTheme, LightTheme, Settings};

/// Apply the saved mode and per-mode themes.
pub fn apply_from_settings(window: Option<&mut Window>, cx: &mut App) {
    let system_dark = is_dark_appearance(
        window
            .as_ref()
            .map(|w| w.appearance())
            .unwrap_or_else(|| cx.window_appearance()),
    );
    let (use_dark, light, dark) = {
        let s = cx.global::<Settings>();
        (s.effective_dark(system_dark), s.light_theme, s.dark_theme)
    };
    if use_dark {
        match dark {
            DarkTheme::Night => Theme::change(ThemeMode::Dark, window, cx),
        }
    } else {
        match light {
            LightTheme::White => Theme::change(ThemeMode::Light, window, cx),
            LightTheme::Sepia => apply_mode_with(ThemeMode::Light, apply_sepia, cx),
        }
    }
}

/// Re-apply the saved appearance, e.g. after macOS switches light / dark.
pub fn reapply(window: &mut Window, cx: &mut App) {
    apply_from_settings(Some(window), cx);
}

fn is_dark_appearance(appearance: WindowAppearance) -> bool {
    matches!(
        appearance,
        WindowAppearance::Dark | WindowAppearance::VibrantDark
    )
}

/// Load a mode's registered theme, overlay custom colors, then refresh once.
///
/// `Theme::update` reloads the registered theme when `mode` changes and would
/// wipe overlays applied in the same closure. `apply_config` both switches mode
/// and counts as "already installed", so a follow-up overlay in that same
/// update keeps one paint. Cloning into a fresh `Rc` marks the install as new
/// even when the active mode's config pointer was already that theme.
///
/// The overlay sets `colors` only, so the tokens are set to match. Otherwise a
/// second apply (opening Settings, say) leaves `colors` as they were while
/// `apply_config` changed the tokens, and `Theme::update` would copy the stock
/// tokens back over the overlay. The stock themes have no gradients to lose.
fn apply_mode_with(mode: ThemeMode, customize: fn(&mut Theme), cx: &mut App) {
    Theme::update(cx, |theme| {
        let base = if mode.is_dark() {
            theme.dark_theme.clone()
        } else {
            theme.light_theme.clone()
        };
        theme.apply_config(&Rc::new((*base).clone()));
        customize(theme);
        theme.tokens = ThemeTokens::from(&theme.colors);
    });
}

fn c(hex: u32) -> Hsla {
    rgb(hex).into()
}

fn apply_sepia(theme: &mut Theme) {
    let paper = c(0xF6EEDC);
    let ink = c(0x4A3424);
    let shelf = c(0xEFE4CB);
    let rule = c(0xE0D0AE);
    let wash = c(0xE8DABB);
    let faded = c(0x8C7457);
    let leather = c(0x7B5534);

    theme.background = paper;
    theme.foreground = ink;
    theme.border = rule;
    theme.input = rule;
    theme.ring = leather;
    theme.muted = wash;
    theme.muted_foreground = faded;
    theme.accent = wash;
    theme.accent_foreground = ink;
    theme.popover = c(0xFAF4E6);
    theme.popover_foreground = ink;
    theme.primary = leather;
    theme.primary_hover = c(0x8A6141);
    theme.primary_active = c(0x6A4829);
    theme.primary_foreground = c(0xFBF6EC);
    theme.secondary = shelf;
    theme.secondary_hover = wash;
    theme.secondary_active = rule;
    theme.secondary_foreground = ink;
    theme.sidebar = shelf;
    theme.sidebar_foreground = ink;
    theme.sidebar_border = rule;
    theme.sidebar_accent = wash;
    theme.sidebar_accent_foreground = ink;
    theme.colors.list = paper;
    theme.list_hover = wash;
    theme.selection = c(0xE6CF9F);
    theme.title_bar = paper;
    theme.title_bar_border = rule;
    theme.scrollbar = Hsla::transparent_black();
    theme.scrollbar_thumb = c(0xCDB993);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::library::ColorMode;
    use gpui_kit::TestAppContext;

    /// Sepia stays after a second apply, as opening Settings does.
    #[gpui_kit::test]
    fn sepia_survives_a_reapply(cx: &mut TestAppContext) {
        cx.update(|cx| {
            gpui_kit::init(cx);
            let mut settings = Settings::default();
            settings.color_mode = ColorMode::Light;
            settings.light_theme = LightTheme::Sepia;
            cx.set_global(settings);
            let paper = c(0xF6EEDC);
            apply_from_settings(None, cx);
            assert_eq!(Theme::global(cx).background, paper);
            apply_from_settings(None, cx);
            assert_eq!(Theme::global(cx).background, paper);
            assert_eq!(Theme::global(cx).tokens.background.color, paper);

            cx.global_mut::<Settings>().light_theme = LightTheme::White;
            apply_from_settings(None, cx);
            assert_ne!(Theme::global(cx).background, paper);
        });
    }
}
