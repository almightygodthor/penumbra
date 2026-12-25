/*
    SPDX-License-Identifier: AGPL-3.0-or-later
    SPDX-FileCopyrightText: 2026 Shomy
*/
use ratatui::style::Color;

use crate::themes::Theme;

pub const fn christmas() -> Theme {
    Theme {
        name: "Christmas",
        id: "christmas",
        is_dark: true,
        // #0f1f18 (Winter Pine)
        background: Color::Rgb(15, 31, 24),
        // #182e24 (Evergreen Surface)
        foreground: Color::Rgb(24, 46, 36),
        // #244536 (Evergreen Highlight)
        highlight: Color::Rgb(36, 69, 54),
        // #f8f5f0 (Warm Snow)
        text: Color::Rgb(248, 245, 240),
        // #ff595e (Holly Red)
        accent: Color::Rgb(255, 89, 94),
        // #ff758f (Cranberry)
        error: Color::Rgb(255, 117, 143),
        // #ffd166 (Star Gold)
        warning: Color::Rgb(255, 209, 102),
        // #a8dadc (Winter Frost)
        info: Color::Rgb(168, 218, 220),
        // #5ed686 (Festive Pine)
        success: Color::Rgb(94, 214, 134),
        // #9eb5a8 (Frosted Sage)
        muted: Color::Rgb(158, 181, 168),
    }
}

#[cfg(test)]
mod tests {
    use crate::themes::load_themes;

    #[test]
    fn christmas_theme_is_registered() {
        let themes = load_themes();
        let theme = themes.get("christmas").expect("christmas theme should be registered")();
        assert_eq!(theme.name, "Christmas");
        assert_eq!(theme.id, "christmas");
    }
}
