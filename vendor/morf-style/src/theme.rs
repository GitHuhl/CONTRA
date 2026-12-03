#![forbid(unsafe_code)]

use crate::color::{Mode, Palette, Pigment};
use morf_layout::SpacingScale;

/// The theme's radii, named by what kind of thing they round -- daisyUI's
/// `--radius-selector` / `--radius-field` / `--radius-box` -- plus the one
/// CSS has no word for: the concave radius a weld's junction turns through.
///
/// ```
/// use morf_style::{Corner, Corners, Theme};
/// let square = Theme { corners: Corners { field: 0.0, ..Corners::DEFAULT }, ..Theme::DEFAULT };
/// assert_eq!(square.corners.get(Corner::Field), 0.0);
/// ```
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Corners {
    /// A toggle, a checkbox, a badge: small things that read as pills.
    pub selector: f64,
    /// A button, an input, a tab: the things a hand aims at.
    pub field: f64,
    /// A card, a panel, a dialog -- and what `Radius::Theme` resolves to.
    pub box_: f64,
    /// The inside of a weld's junction, where two frames meet.
    pub concave: f64,
}
impl Corners {
    pub const DEFAULT: Self = Self {
        selector: 12.0,
        field: 8.0,
        box_: 18.0,
        concave: 14.0,
    };
    /// Restrained corners for a dense instrument panel: a few pixels on
    /// every kind of thing, so panels read as plates rather than cards.
    /// Pills (`.pill()`) stay round.
    ///
    /// A node with no `.radius(..)` rounds by `box_`, under any preset; one
    /// that must stay square says `.radius(0)`.
    ///
    /// ```
    /// use morf_style::{Corners, Theme};
    /// let panel = Theme { corners: Corners::TIGHT, ..Theme::DEFAULT };
    /// assert!(panel.is_valid());
    /// assert!(Corners::TIGHT.box_ < Corners::DEFAULT.field);
    /// ```
    pub const TIGHT: Self = Self {
        selector: 4.0,
        field: 3.0,
        box_: 4.0,
        concave: 3.0,
    };

    /// The radius this kind of thing rounds by.
    ///
    /// ```
    /// use morf_style::{Corner, Corners};
    /// assert_eq!(Corners::DEFAULT.get(Corner::Box), Corners::DEFAULT.box_);
    /// ```
    pub fn get(self, c: Corner) -> f64 {
        match c {
            Corner::Selector => self.selector,
            Corner::Field => self.field,
            Corner::Box => self.box_,
        }
    }
    pub fn is_valid(self) -> bool {
        [self.selector, self.field, self.box_, self.concave]
            .iter()
            .all(|v| v.is_finite() && *v >= 0.0)
    }
    /// Every radius multiplied, for [`Radius::Scale`](crate::Radius::Scale).
    ///
    /// ```
    /// use morf_style::Corners;
    /// assert_eq!(Corners::DEFAULT.scaled(0.).map(|c| c.box_), Some(0.));
    /// ```
    pub fn scaled(self, scale: f64) -> Option<Self> {
        if !scale.is_finite() || scale < 0.0 {
            return None;
        }
        Some(Self {
            selector: self.selector * scale,
            field: self.field * scale,
            box_: self.box_ * scale,
            concave: self.concave * scale,
        })
    }
}
impl Default for Corners {
    fn default() -> Self {
        Self::DEFAULT
    }
}

/// Which of the theme's radii a node rounds by: `.radius(Corner::Field)`.
///
/// ```
/// use morf_style::{Corner, Radius};
/// assert_eq!(Radius::from(Corner::Field), Radius::Token(Corner::Field));
/// ```
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Corner {
    Selector,
    Field,
    Box,
}

/// The sizes the text roles resolve to, in pixels: `title(..)`, `body(..)`
/// and `caption(..)` in `morf-scene` read these at resolve time, so a theme
/// that re-tunes them re-tunes every heading.
///
/// ```
/// use morf_style::{Theme, TypeScale};
/// let big = Theme { type_scale: TypeScale { title: 24.0, ..TypeScale::DEFAULT }, ..Theme::DEFAULT };
/// assert_eq!(big.type_scale.body, 13.0);
/// ```
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TypeScale {
    pub title: f64,
    pub body: f64,
    pub caption: f64,
}
impl TypeScale {
    pub const DEFAULT: Self = Self {
        title: 18.0,
        body: 13.0,
        caption: 11.0,
    };
    fn is_valid(self) -> bool {
        [self.title, self.body, self.caption]
            .iter()
            .all(|v| v.is_finite() && *v > 0.0)
    }
}
impl Default for TypeScale {
    fn default() -> Self {
        Self::DEFAULT
    }
}

/// Curated default looks for audio plugins and studio tools.
///
/// Each preset pairs a complete [`Palette`] with matching [`Corners`],
/// [`TypeScale`], and stroke tuning via [`Theme::look`].
///
/// ```
/// use morf_style::{Look, Theme};
/// let theme = Theme::look(Look::StudioDark);
/// assert!(theme.is_valid());
/// ```
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum Look {
    /// Default neutral dark DAW look.
    #[default]
    StudioDark,
    /// Warm hardware console look with amber accents.
    AnalogWarm,
    /// Crisp cool mastering and analyzer look.
    IceLab,
    /// Accessibility-first high-contrast dark look.
    HighContrast,
    /// Clean daylight look.
    PaperLight,
}

impl Look {
    /// Every built-in look, in presentation order.
    pub const ALL: [Self; 5] = [
        Self::StudioDark,
        Self::AnalogWarm,
        Self::IceLab,
        Self::HighContrast,
        Self::PaperLight,
    ];

    /// The [`Palette`] tuned for this look.
    pub const fn palette(self) -> Palette {
        Palette::look(self)
    }

    /// The full [`Theme`] tuned for this look.
    pub const fn theme(self) -> Theme {
        Theme::look(self)
    }
}

impl Palette {
    /// A curated [`Palette`] for one of MORF's built-in [`Look`] presets.
    pub const fn look(look: Look) -> Self {
        match look {
            Look::StudioDark => Self {
                mode: Mode::Dark,
                neutral: Pigment::new(250.0, 0.008),
                primary: Pigment::new(230.0, 0.14),
                secondary: Pigment::new(175.0, 0.12),
                tertiary: Pigment::new(295.0, 0.12),
                ..Self::NEUTRAL
            },
            Look::AnalogWarm => Self {
                mode: Mode::Dark,
                neutral: Pigment::new(55.0, 0.016),
                primary: Pigment::new(62.0, 0.15),
                secondary: Pigment::new(35.0, 0.14),
                tertiary: Pigment::new(150.0, 0.11),
                step: 0.048,
                ground: Some(0.20),
                ..Self::NEUTRAL
            },
            Look::IceLab => Self {
                mode: Mode::Dark,
                neutral: Pigment::new(235.0, 0.022),
                primary: Pigment::new(205.0, 0.145),
                secondary: Pigment::new(255.0, 0.13),
                tertiary: Pigment::new(165.0, 0.12),
                step: 0.042,
                ground: Some(0.17),
                ..Self::NEUTRAL
            },
            Look::HighContrast => Self {
                mode: Mode::Dark,
                neutral: Pigment::GREY,
                primary: Pigment::new(92.0, 0.18),
                secondary: Pigment::new(210.0, 0.16),
                tertiary: Pigment::new(320.0, 0.16),
                step: 0.075,
                hover: 0.14,
                ground: Some(0.08),
                ..Self::NEUTRAL
            },
            Look::PaperLight => Self {
                mode: Mode::Light,
                neutral: Pigment::new(85.0, 0.008),
                primary: Pigment::new(248.0, 0.16),
                secondary: Pigment::new(195.0, 0.13),
                tertiary: Pigment::new(35.0, 0.14),
                hover: 0.10,
                ground: Some(0.95),
                ..Self::NEUTRAL
            },
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Theme {
    pub corners: Corners,
    pub spacing: SpacingScale,
    pub palette: Palette,
    pub stroke_width: f64,
    /// Default text size in pixels.
    pub text: f64,
    /// The text roles' sizes.
    pub type_scale: TypeScale,
    /// The unit every control size multiplies: daisyUI's `--size-field`. One
    /// number rescales every button, knob, toggle and slider in the tree.
    pub control: f64,
    /// The face [`icon`](../morf_scene/fn.icon.html) draws its symbol in,
    /// unless the icon names its own with `.font(f)`.
    pub icon_font: Option<morf_text::Font>,
}
impl Default for Theme {
    fn default() -> Self {
        Self::DEFAULT
    }
}
/// `Ui::new(Look::StudioDark)`, `ui.set_theme(Look::PaperLight)`.
impl From<Look> for Theme {
    fn from(look: Look) -> Self {
        Self::look(look)
    }
}

impl Theme {
    /// Every default, as a `const`, so an application's theme file can state
    /// what differs and spread the rest:
    ///
    /// ```
    /// # use morf_style::{Palette, Pigment, Theme};
    /// pub const SKIN: Theme = Theme {
    ///     palette: Palette {
    ///         primary: Pigment::new(242.0, 0.131),
    ///         ..Palette::NEUTRAL
    ///     },
    ///     ..Theme::DEFAULT
    /// };
    /// ```
    ///
    /// `Default::default()` is not usable in a `const`, and a theme that has
    /// to restate every field to be one is a theme that drifts from the
    /// crate's defaults silently.
    pub const DEFAULT: Self = Self {
        corners: Corners::DEFAULT,
        spacing: SpacingScale::DEFAULT,
        palette: Palette::NEUTRAL,
        stroke_width: 1.5,
        text: 14.0,
        type_scale: TypeScale::DEFAULT,
        control: 4.0,
        icon_font: None,
    };

    /// Construct a curated [`Theme`] from a built-in [`Look`].
    pub const fn look(look: Look) -> Self {
        let (corners, stroke_width, type_scale) = match look {
            Look::StudioDark => (Corners::TIGHT, 1.25, TypeScale::DEFAULT),
            Look::AnalogWarm => (
                Corners {
                    selector: 6.0,
                    field: 5.0,
                    box_: 8.0,
                    concave: 6.0,
                },
                1.5,
                TypeScale::DEFAULT,
            ),
            Look::IceLab => (Corners::TIGHT, 1.0, TypeScale::DEFAULT),
            Look::HighContrast => (
                Corners::TIGHT,
                2.0,
                TypeScale {
                    title: 19.0,
                    body: 14.0,
                    caption: 12.0,
                },
            ),
            Look::PaperLight => (Corners::DEFAULT, 1.5, TypeScale::DEFAULT),
        };
        Self {
            corners,
            spacing: SpacingScale::DEFAULT,
            palette: Palette::look(look),
            stroke_width,
            text: 14.0,
            type_scale,
            control: 4.0,
            icon_font: None,
        }
    }

    pub fn is_valid(&self) -> bool {
        self.corners.is_valid()
            && self.spacing.is_valid()
            && self.palette.is_valid()
            && self.stroke_width.is_finite()
            && self.stroke_width >= 0.0
            && self.text.is_finite()
            && self.text > 0.0
            && self.type_scale.is_valid()
            && self.control.is_finite()
            && self.control > 0.0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn all_looks_are_valid_and_legible() {
        assert_eq!(Look::default(), Look::StudioDark);
        for look in Look::ALL {
            let theme = Theme::look(look);
            let palette = Palette::look(look);
            assert!(theme.is_valid(), "{look:?} theme should be valid");
            assert_eq!(theme.palette, palette);
            assert_eq!(look.theme(), theme);
            assert_eq!(look.palette(), palette);
            assert!(
                palette
                    .on(palette.background())
                    .contrast(palette.background())
                    >= Palette::AA_TEXT
            );
            assert!(palette.on(palette.surface()).contrast(palette.surface()) >= Palette::AA_TEXT);
            assert!(palette.primary().contrast(palette.surface()) >= Palette::UI_NONTEXT);
        }
        let hc = Palette::look(Look::HighContrast);
        assert!(hc.on(hc.background()).contrast(hc.background()) >= Palette::AAA_TEXT);
        assert!(hc.on(hc.surface()).contrast(hc.surface()) >= Palette::AAA_TEXT);
        assert_eq!(Palette::look(Look::PaperLight).mode, Mode::Light);
    }

    #[test]
    fn all_looks_have_distinct_surfaces_and_accents() {
        let palettes: Vec<_> = Look::ALL.into_iter().map(Palette::look).collect();
        for i in 0..palettes.len() {
            for j in (i + 1)..palettes.len() {
                assert_ne!(
                    palettes[i].surface(),
                    palettes[j].surface(),
                    "{:?} and {:?} share a surface colour",
                    Look::ALL[i],
                    Look::ALL[j],
                );
                assert_ne!(
                    palettes[i].primary(),
                    palettes[j].primary(),
                    "{:?} and {:?} share a primary accent",
                    Look::ALL[i],
                    Look::ALL[j],
                );
            }
        }
    }
}
