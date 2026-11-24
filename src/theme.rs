//! Colour themes: dark (default), light, dark blue and gray.

use egui::{Color32, Visuals};
use serde::{Deserialize, Serialize};

/// A selectable colour theme.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum Theme {
    /// egui's dark palette.
    #[default]
    Dark,
    /// egui's light palette.
    Light,
    /// Dark navy backgrounds with blue accents.
    DarkBlue,
    /// Medium-gray backgrounds, lower contrast than Dark.
    Gray,
}

/// Background colours that define a custom dark-based palette.
struct Palette {
    panel: Color32,
    window: Color32,
    extreme: Color32,
    faint: Color32,
    widget: Color32,
    hovered: Color32,
    selection: Color32,
}

impl Theme {
    /// Every theme, in menu order.
    pub const ALL: [Self; 4] = [Self::Dark, Self::Light, Self::DarkBlue, Self::Gray];

    /// Display name for menus.
    pub fn label(self) -> &'static str {
        match self {
            Self::Dark => "Dark",
            Self::Light => "Light",
            Self::DarkBlue => "Dark Blue",
            Self::Gray => "Gray",
        }
    }

    /// Whether egui should treat this theme as light or dark.
    fn base(self) -> egui::Theme {
        match self {
            Self::Light => egui::Theme::Light,
            Self::Dark | Self::DarkBlue | Self::Gray => egui::Theme::Dark,
        }
    }

    /// Colour used to draw folder icons and names.
    pub fn folder_color(self) -> Color32 {
        match self {
            Self::Light => Color32::from_rgb(184, 120, 10),
            Self::Dark | Self::DarkBlue | Self::Gray => Color32::from_rgb(250, 186, 60),
        }
    }

    /// Build the egui visuals for this theme.
    fn visuals(self) -> Visuals {
        let palette = match self {
            Self::Dark => return Visuals::dark(),
            Self::Light => return Visuals::light(),
            Self::DarkBlue => Palette {
                panel: Color32::from_rgb(22, 28, 44),
                window: Color32::from_rgb(28, 36, 56),
                extreme: Color32::from_rgb(14, 18, 30),
                faint: Color32::from_rgb(30, 38, 60),
                widget: Color32::from_rgb(38, 50, 80),
                hovered: Color32::from_rgb(52, 70, 112),
                selection: Color32::from_rgb(40, 90, 170),
            },
            Self::Gray => Palette {
                panel: Color32::from_rgb(64, 64, 68),
                window: Color32::from_rgb(72, 72, 76),
                extreme: Color32::from_rgb(52, 52, 56),
                faint: Color32::from_rgb(70, 70, 74),
                widget: Color32::from_rgb(84, 84, 90),
                hovered: Color32::from_rgb(100, 100, 108),
                selection: Color32::from_rgb(90, 110, 140),
            },
        };
        let mut visuals = Visuals::dark();
        visuals.panel_fill = palette.panel;
        visuals.window_fill = palette.window;
        visuals.extreme_bg_color = palette.extreme;
        visuals.faint_bg_color = palette.faint;
        visuals.selection.bg_fill = palette.selection;
        let widgets = &mut visuals.widgets;
        widgets.noninteractive.bg_fill = palette.panel;
        widgets.noninteractive.weak_bg_fill = palette.panel;
        widgets.inactive.bg_fill = palette.widget;
        widgets.inactive.weak_bg_fill = palette.widget;
        widgets.hovered.bg_fill = palette.hovered;
        widgets.hovered.weak_bg_fill = palette.hovered;
        widgets.active.bg_fill = palette.selection;
        widgets.active.weak_bg_fill = palette.selection;
        widgets.open.weak_bg_fill = palette.widget;
        visuals
    }

    /// Install this theme into the egui context.
    ///
    /// # Arguments
    ///
    /// * `ctx` - The egui context to restyle.
    pub fn apply(self, ctx: &egui::Context) {
        let base = self.base();
        // Pin the light/dark preference so the OS theme cannot override our choice,
        // then replace that slot's visuals with our palette.
        ctx.set_theme(base);
        ctx.set_visuals_of(base, self.visuals());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_theme_has_distinct_panel_colour() {
        let fills: Vec<Color32> = Theme::ALL.iter().map(|t| t.visuals().panel_fill).collect();
        for (index, fill) in fills.iter().enumerate() {
            assert!(
                !fills[index + 1..].contains(fill),
                "duplicate fill {fill:?}"
            );
        }
    }

    #[test]
    fn only_light_theme_is_light() {
        assert!(!Theme::Light.visuals().dark_mode);
        assert!(Theme::DarkBlue.visuals().dark_mode);
        assert!(Theme::Gray.visuals().dark_mode);
        assert_eq!(Theme::default(), Theme::Dark);
    }

    #[test]
    fn apply_selects_matching_base_theme() {
        let ctx = egui::Context::default();
        Theme::Light.apply(&ctx);
        assert_eq!(ctx.theme(), egui::Theme::Light);
        Theme::Gray.apply(&ctx);
        assert_eq!(ctx.theme(), egui::Theme::Dark);
    }
}
