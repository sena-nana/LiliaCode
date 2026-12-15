use nana_ui::icons_tabler as tabler;
use nana_ui::runtime::SemanticColorRole;
use nana_ui::settings::AppearanceSettings;
use nana_ui::theme::{
    AccentRamp, ButtonVariantDraft, CompiledTheme, ElevationRole, FieldChromeDraft,
    InputRecipeDraft, RadiusTier, ScrollbarMetrics, ScrollbarRecipeDraft, SemanticColor,
    SemanticColorMix, SemanticPalette, ShadowToken, ShapeRecipe, ThemeAppearance, ThemeDefinition,
    ThemeId, ThemeMetrics, ThemeTokens, ToastGlyphs, ToastIndicator, ToastRecipeDraft,
    builtin_theme_arc,
};

pub(crate) const CAPSULE_SHAPE: ShapeRecipe = ShapeRecipe {
    button: RadiusTier::Full,
    icon_button: RadiusTier::Full,
    tag: RadiusTier::Full,
    field: RadiusTier::Md,
    select: RadiusTier::Md,
    list_item: RadiusTier::Full,
    segmented: RadiusTier::Full,
    menu_row: RadiusTier::Md,
    tab: RadiusTier::Full,
    radio_row: RadiusTier::Md,
    tree_row: RadiusTier::Md,
};

fn capsule_metrics(base: ThemeMetrics) -> ThemeMetrics {
    let scale = (base.radius_md / 10.0).clamp(0.6, 2.0);
    ThemeMetrics {
        radius_xs: (4.0 * scale).round(),
        radius_sm: (8.0 * scale).round(),
        radius_md: (12.0 * scale).round(),
        radius_lg: (16.0 * scale).round(),
        radius_xl: (20.0 * scale).round(),
        radius_xxl: (24.0 * scale).round(),
        compact_control_padding_x: 10.0,
        control_padding_x: 14.0,
        large_control_padding_x: 18.0,
        field_padding_x: 11.0,
        scrollbar: ScrollbarMetrics {
            thickness: 10.0,
            track_inset: 2.0,
            thumb_thickness: 5.0,
            thumb_active_thickness: 7.0,
            ..base.scrollbar
        },
        ..base
    }
}

fn dark_accent_ramp() -> AccentRamp {
    AccentRamp {
        base: SemanticColor::rgb8(34, 122, 105),
        strong: SemanticColor::rgb8(26, 98, 84),
        on_soft: SemanticColor::rgb8(142, 213, 197),
        text: SemanticColor::rgb8(255, 255, 255),
        soft_alpha: 0.16,
        soft_hover_alpha: 0.22,
        soft_pressed_alpha: 0.26,
        focus: SemanticColor::rgba8(72, 174, 152, 0.24),
    }
}

fn light_accent_ramp() -> AccentRamp {
    AccentRamp {
        base: SemanticColor::rgb8(31, 115, 99),
        strong: SemanticColor::rgb8(20, 79, 68),
        on_soft: SemanticColor::rgb8(22, 87, 74),
        text: SemanticColor::rgb8(255, 255, 255),
        soft_alpha: 0.12,
        soft_hover_alpha: 0.18,
        soft_pressed_alpha: 0.24,
        focus: SemanticColor::rgba8(31, 115, 99, 0.20),
    }
}

pub(crate) fn lilia_palette(appearance: ThemeAppearance) -> (SemanticPalette, AccentRamp) {
    match appearance {
        ThemeAppearance::Light => {
            let accent = light_accent_ramp();
            let palette = SemanticPalette {
                background: SemanticColor::rgb8(250, 248, 245),
                surface: SemanticColor::rgb8(240, 237, 231),
                subtle: SemanticColor::rgb8(233, 229, 221),
                raised: SemanticColor::rgb8(255, 255, 255),
                header: SemanticColor::rgb8(244, 241, 236),
                hover: SemanticColor::rgb8(229, 224, 215),
                active: SemanticColor::rgb8(221, 215, 204),
                selected: SemanticColor::rgb8(231, 226, 217),
                selected_hover: SemanticColor::rgb8(223, 217, 206),
                selected_pressed: SemanticColor::rgb8(214, 207, 194),
                border: SemanticColor::rgb8(211, 205, 195),
                border_soft: SemanticColor::rgb8(224, 219, 210),
                border_strong: SemanticColor::rgb8(184, 177, 165),
                text: SemanticColor::rgb8(31, 30, 27),
                muted: SemanticColor::rgb8(95, 91, 83),
                faint: SemanticColor::rgb8(135, 130, 121),
                accent: accent.base,
                accent_strong: accent.strong,
                accent_soft: accent.soft(),
                accent_soft_hover: accent.soft_hover(),
                accent_soft_pressed: accent.soft_pressed(),
                accent_on_soft: accent.on_soft,
                accent_text: accent.text,
                focus_surface: accent.focus,
                focus_border: SemanticColor::rgb8(148, 142, 132),
                focus_text: SemanticColor::rgb8(255, 255, 255),
                highlight: accent.base,
                highlight_hover: SemanticColor::rgb8(25, 97, 83),
                highlight_pressed: accent.strong,
                highlight_text: accent.text,
                success: SemanticColor::rgb8(31, 128, 70),
                warning: SemanticColor::rgb8(170, 114, 24),
                danger: SemanticColor::rgb8(194, 58, 58),
            };
            (palette, accent)
        }
        ThemeAppearance::Dark | ThemeAppearance::Custom => {
            let accent = dark_accent_ramp();
            let palette = SemanticPalette {
                background: SemanticColor::rgb8(20, 20, 18),
                surface: SemanticColor::rgb8(29, 28, 26),
                subtle: SemanticColor::rgb8(36, 35, 32),
                raised: SemanticColor::rgb8(36, 35, 32),
                header: SemanticColor::rgb8(27, 26, 24),
                hover: SemanticColor::rgb8(46, 45, 41),
                active: SemanticColor::rgb8(54, 52, 47),
                selected: SemanticColor::rgb8(47, 46, 42),
                selected_hover: SemanticColor::rgb8(56, 54, 49),
                selected_pressed: SemanticColor::rgb8(43, 42, 38),
                border: SemanticColor::rgb8(58, 56, 51),
                border_soft: SemanticColor::rgb8(52, 50, 46),
                border_strong: SemanticColor::rgb8(77, 74, 68),
                text: SemanticColor::rgb8(236, 234, 228),
                muted: SemanticColor::rgb8(164, 160, 150),
                faint: SemanticColor::rgb8(118, 114, 106),
                accent: accent.base,
                accent_strong: accent.strong,
                accent_soft: accent.soft(),
                accent_soft_hover: accent.soft_hover(),
                accent_soft_pressed: accent.soft_pressed(),
                accent_on_soft: accent.on_soft,
                accent_text: accent.text,
                focus_surface: accent.focus,
                focus_border: SemanticColor::rgb8(96, 93, 86),
                focus_text: SemanticColor::rgb8(255, 255, 255),
                highlight: accent.base,
                highlight_hover: SemanticColor::rgb8(43, 140, 121),
                highlight_pressed: accent.strong,
                highlight_text: accent.text,
                success: SemanticColor::rgb8(82, 184, 118),
                warning: SemanticColor::rgb8(218, 169, 92),
                danger: SemanticColor::rgb8(228, 114, 114),
            };
            (palette, accent)
        }
    }
}

/// Build the full product [`ThemeDefinition`] with warm neutral surfaces,
/// sage teal accent ramp, and solid high-contrast `ButtonKind::Primary` recipe.
pub(crate) fn build_lilia_theme_definition(
    appearance: ThemeAppearance,
    appearance_settings: AppearanceSettings,
) -> ThemeDefinition {
    let (palette, accent) = lilia_palette(appearance);
    let metrics = capsule_metrics(appearance_settings.metrics());
    let mut tokens = ThemeTokens::new(palette, metrics)
        .with_workspace_corners(appearance_settings.workspace_corners_enabled())
        .with_backdrop(
            appearance_settings
                .window_material()
                .wants_transparent_surface(),
            appearance_settings.backdrop_target(),
            appearance_settings.backdrop_opacity(),
            appearance_settings.titlebar_follows_sidebar(),
        );
    tokens.metrics = metrics;

    let mut definition = tokens.definition(appearance);
    definition.id = ThemeId::new(match appearance {
        ThemeAppearance::Light => "lilia.light",
        _ => "lilia.dark",
    });
    definition.display_name = match appearance {
        ThemeAppearance::Light => "LiliaCode Light".into(),
        _ => "LiliaCode Dark".into(),
    };
    definition.tokens.foundation.accent = accent;
    definition = definition.with_shape(CAPSULE_SHAPE);
    definition.components.button = definition
        .components
        .button
        .with(
            nana_ui::ButtonKind::Primary,
            ButtonVariantDraft {
                foreground: Some(SemanticColorRole::AccentText),
                background: Some(Some(SemanticColorRole::Accent)),
                border: Some(None),
                hovered_background: Some(SemanticColorRole::HighlightHover),
                pressed_background: Some(SemanticColorRole::HighlightPressed),
            },
        )
        .with(
            nana_ui::ButtonKind::Subtle,
            ButtonVariantDraft {
                foreground: Some(SemanticColorRole::Text),
                background: Some(Some(SemanticColorRole::Selected)),
                border: Some(None),
                hovered_background: Some(SemanticColorRole::SelectedHover),
                pressed_background: Some(SemanticColorRole::SelectedPressed),
            },
        )
        .with(
            nana_ui::ButtonKind::Selected,
            ButtonVariantDraft {
                foreground: Some(SemanticColorRole::AccentOnSoft),
                background: Some(Some(SemanticColorRole::AccentSoft)),
                border: Some(None),
                hovered_background: Some(SemanticColorRole::AccentSoftHover),
                pressed_background: Some(SemanticColorRole::AccentSoftPressed),
            },
        );
    definition = definition.with_recipe_fields(InputRecipeDraft {
        field: FieldChromeDraft {
            focus_border: Some(SemanticColorRole::BorderStrong),
            ..Default::default()
        },
        ..Default::default()
    });
    let (thumb, thumb_hot, thumb_active) = match appearance {
        ThemeAppearance::Light => (
            SemanticColorMix::alpha(SemanticColorRole::Muted, 0.40),
            SemanticColorMix::alpha(SemanticColorRole::Accent, 0.72),
            SemanticColorMix::role(SemanticColorRole::AccentStrong),
        ),
        ThemeAppearance::Dark | ThemeAppearance::Custom => (
            SemanticColorMix::alpha(SemanticColorRole::Muted, 0.55),
            SemanticColorMix::alpha(SemanticColorRole::Accent, 0.78),
            SemanticColorMix::role(SemanticColorRole::Accent),
        ),
    };
    definition = definition.with_recipe_fields(ScrollbarRecipeDraft {
        thumb: Some(thumb),
        thumb_hot: Some(thumb_hot),
        thumb_active: Some(thumb_active),
        track: Some(None),
        track_hot: Some(Some(SemanticColorMix::role(SemanticColorRole::Subtle))),
        track_resident: Some(Some(SemanticColorMix::role(SemanticColorRole::Subtle))),
        track_border: Some(None),
        thumb_border: Some(None),
        thumb_border_hot: Some(None),
        ..Default::default()
    });
    definition = definition.with_recipe_fields(ToastRecipeDraft {
        radius: Some(RadiusTier::Xl),
        control_radius: Some(RadiusTier::Full),
        background: Some(SemanticColorRole::Raised),
        border: Some(Some(SemanticColorRole::BorderSoft)),
        elevation: Some(Some(ElevationRole::Surface)),
        action_kind: Some(nana_ui::ButtonKind::Subtle),
        title_max_lines: Some(3),
        description_max_lines: Some(6),
        indicator: Some(ToastIndicator::Glyph {
            size: 18.0,
            glyphs: ToastGlyphs {
                info: tabler::INFO_CIRCLE,
                success: tabler::CIRCLE_CHECK,
                warning: tabler::ALERT_TRIANGLE,
                danger: tabler::ALERT_CIRCLE,
            },
        }),
        ..Default::default()
    });
    definition.effects.surface = match appearance {
        ThemeAppearance::Light => ShadowToken {
            color: SemanticColor::rgba8(28, 25, 21, 0.09),
            offset_x: 0.0,
            offset_y: 4.0,
            blur_radius: 18.0,
            spread_radius: -2.0,
            inset: false,
        },
        ThemeAppearance::Dark | ThemeAppearance::Custom => ShadowToken {
            color: SemanticColor::rgba(0.0, 0.0, 0.0, 0.42),
            offset_x: 0.0,
            offset_y: 6.0,
            blur_radius: 22.0,
            spread_radius: -2.0,
            inset: false,
        },
    };
    definition.bump()
}

pub(crate) fn compile_lilia_theme(
    appearance: ThemeAppearance,
    appearance_settings: AppearanceSettings,
) -> std::sync::Arc<CompiledTheme> {
    build_lilia_theme_definition(appearance, appearance_settings)
        .compile()
        .map(std::sync::Arc::new)
        .unwrap_or_else(|_| builtin_theme_arc(appearance))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn relative_luminance(c: SemanticColor) -> f32 {
        let lin = |ch: f32| {
            if ch <= 0.03928 {
                ch / 12.92
            } else {
                ((ch + 0.055) / 1.055).powf(2.4)
            }
        };
        0.2126 * lin(c.r) + 0.7152 * lin(c.g) + 0.0722 * lin(c.b)
    }

    fn contrast_ratio(fg: SemanticColor, bg: SemanticColor) -> f32 {
        let l1 = relative_luminance(fg);
        let l2 = relative_luminance(bg);
        let (hi, lo) = if l1 >= l2 { (l1, l2) } else { (l2, l1) };
        (hi + 0.05) / (lo + 0.05)
    }

    fn composite_over(fg: SemanticColor, bg: SemanticColor) -> SemanticColor {
        let a = fg.a.clamp(0.0, 1.0);
        SemanticColor::rgba(
            fg.r * a + bg.r * (1.0 - a),
            fg.g * a + bg.g * (1.0 - a),
            fg.b * a + bg.b * (1.0 - a),
            1.0,
        )
    }

    #[test]
    fn theme_definitions_compile_and_meet_wcag_aa_contrast() {
        for appearance in [ThemeAppearance::Dark, ThemeAppearance::Light] {
            let def = build_lilia_theme_definition(appearance, AppearanceSettings::default());
            let compiled = def.compile().expect("lilia theme compiles");
            let primary = compiled
                .recipes()
                .button()
                .variant(nana_ui::ButtonKind::Primary);
            assert_eq!(primary.background, Some(SemanticColorRole::Accent));
            assert_eq!(primary.foreground, SemanticColorRole::AccentText);

            let subtle = compiled
                .recipes()
                .button()
                .variant(nana_ui::ButtonKind::Subtle);
            assert_eq!(subtle.background, Some(SemanticColorRole::Selected));
            assert_eq!(subtle.border, None);
            assert_eq!(subtle.foreground, SemanticColorRole::Text);

            let selected = compiled
                .recipes()
                .button()
                .variant(nana_ui::ButtonKind::Selected);
            assert_eq!(selected.background, Some(SemanticColorRole::AccentSoft));
            assert_eq!(selected.border, None);
            assert_eq!(selected.foreground, SemanticColorRole::AccentOnSoft);
            assert_eq!(
                compiled.recipes().input().field.focus_border,
                SemanticColorRole::BorderStrong
            );
            assert_eq!(compiled.recipes().toast().radius, RadiusTier::Xl);
            assert_eq!(compiled.recipes().toast().control_radius, RadiusTier::Full);
            assert_eq!(compiled.recipes().scrollbar().track, None);

            let (palette, _) = lilia_palette(appearance);
            assert!(
                contrast_ratio(palette.text, palette.background) >= 4.5,
                "{appearance:?}: text on background"
            );
            assert!(
                contrast_ratio(palette.text, palette.surface) >= 4.5,
                "{appearance:?}: text on surface"
            );
            assert!(
                contrast_ratio(palette.text, palette.raised) >= 4.5,
                "{appearance:?}: text on raised"
            );
            assert!(
                contrast_ratio(palette.text, palette.selected) >= 4.5,
                "{appearance:?}: text on selected (subtle button) = {}",
                contrast_ratio(palette.text, palette.selected)
            );
            assert!(
                contrast_ratio(palette.muted, palette.background) >= 4.5,
                "{appearance:?}: muted on background"
            );
            assert!(
                contrast_ratio(palette.accent_text, palette.accent) >= 4.5,
                "{appearance:?}: accent_text on accent = {}",
                contrast_ratio(palette.accent_text, palette.accent)
            );
            let soft_bg = composite_over(palette.accent_soft, palette.background);
            assert!(
                contrast_ratio(palette.accent_on_soft, soft_bg) >= 4.5,
                "{appearance:?}: accent_on_soft on accent_soft = {}",
                contrast_ratio(palette.accent_on_soft, soft_bg)
            );

            let mut larger = AppearanceSettings::default();
            larger.set_standard_radius(16.0);
            let scaled = build_lilia_theme_definition(appearance, larger)
                .compile()
                .expect("scaled theme compiles");
            assert!(scaled.metrics().radius_md > compiled.metrics().radius_md);
            assert!(scaled.metrics().radius_lg > compiled.metrics().radius_lg);
        }
    }
}
