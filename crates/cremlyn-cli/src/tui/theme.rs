use ratatui::style::Color;

/// Curated color themes for Cremlyn's interactive TUI.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum ThemeId {
    CremlynForest,
    WineSand,
    CoolTealIce,
    BlackLime,
    ObsidianSunburst,
    EspressoMango,
    PrismRainbow,
    MidnightCobalt,
    ObsidianAmber,
    NordicFrost,
    TwilightRose,
    MochaLavender,
    CrimsonForge,
    PhosphorMono,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct ThemePalette {
    pub(super) canvas: Color,
    pub(super) forest: Color,
    pub(super) border: Color,
    pub(super) butter: Color,
    pub(super) sage: Color,
    pub(super) mint: Color,
    pub(super) amber: Color,
    pub(super) coral: Color,
}

impl ThemeId {
    pub(super) const ALL: [ThemeId; 14] = [
        ThemeId::CremlynForest,
        ThemeId::WineSand,
        ThemeId::CoolTealIce,
        ThemeId::BlackLime,
        ThemeId::ObsidianSunburst,
        ThemeId::EspressoMango,
        ThemeId::PrismRainbow,
        ThemeId::MidnightCobalt,
        ThemeId::ObsidianAmber,
        ThemeId::NordicFrost,
        ThemeId::TwilightRose,
        ThemeId::MochaLavender,
        ThemeId::CrimsonForge,
        ThemeId::PhosphorMono,
    ];

    pub(super) fn slug(self) -> &'static str {
        match self {
            Self::CremlynForest => "cremlyn",
            Self::WineSand => "wine-sand",
            Self::CoolTealIce => "cool-teal",
            Self::BlackLime => "black-lime",
            Self::ObsidianSunburst => "obsidian-sunburst",
            Self::EspressoMango => "espresso-mango",
            Self::PrismRainbow => "rainbow",
            Self::MidnightCobalt => "midnight",
            Self::ObsidianAmber => "obsidian",
            Self::NordicFrost => "nordic",
            Self::TwilightRose => "twilight",
            Self::MochaLavender => "mocha",
            Self::CrimsonForge => "crimson",
            Self::PhosphorMono => "mono",
        }
    }

    pub(super) fn from_slug(slug: &str) -> Self {
        match slug.trim().to_ascii_lowercase().as_str() {
            "wine-sand" | "wine" => Self::WineSand,
            "cool-teal" | "teal-ice" => Self::CoolTealIce,
            "black-lime" | "lime" => Self::BlackLime,
            "obsidian-sunburst" | "sunburst" => Self::ObsidianSunburst,
            "espresso-mango" | "espresso" | "mango" => Self::EspressoMango,
            "rainbow" | "prism" => Self::PrismRainbow,
            "midnight" => Self::MidnightCobalt,
            "obsidian" => Self::ObsidianAmber,
            "nordic" => Self::NordicFrost,
            "twilight" | "sakura" => Self::TwilightRose,
            "mocha" | "catppuccin" => Self::MochaLavender,
            "crimson" => Self::CrimsonForge,
            "mono" | "phosphor" => Self::PhosphorMono,
            _ => Self::CremlynForest,
        }
    }

    pub(super) fn name(self) -> &'static str {
        match self {
            Self::CremlynForest => "Cremlyn Forest",
            Self::WineSand => "Wine & Sand",
            Self::CoolTealIce => "Cool Teal & Ice",
            Self::BlackLime => "Black & Lime",
            Self::ObsidianSunburst => "Obsidian & Sunburst",
            Self::EspressoMango => "Espresso & Mango",
            Self::PrismRainbow => "Prism Rainbow",
            Self::MidnightCobalt => "Midnight Cobalt",
            Self::ObsidianAmber => "Obsidian Amber",
            Self::NordicFrost => "Nordic Frost",
            Self::TwilightRose => "Twilight Rose",
            Self::MochaLavender => "Mocha Lavender",
            Self::CrimsonForge => "Crimson Forge",
            Self::PhosphorMono => "Phosphor Mono",
        }
    }

    pub(super) fn tagline(self) -> &'static str {
        match self {
            Self::CremlynForest => "Signature deep emerald observatory with warm butter highlights",
            Self::WineSand => "Rich wine red (#7F011F) paired with warm light sand (#F5EBD0)",
            Self::CoolTealIce => {
                "Vivid cool teal (#0096C7) contrasted with crisp icy white (#F1FAFE)"
            }
            Self::BlackLime => "Pure OLED black (#000000) charged with electric lime (#C6FF34)",
            Self::ObsidianSunburst => {
                "Deep obsidian purple (#3C1950) lit by sunburst yellow (#FFEB55)"
            }
            Self::EspressoMango => {
                "Dark espresso brown (#2C1F14) with mango orange (#FF9F1C) and vanilla (#FFF1D6)"
            }
            Self::PrismRainbow => {
                "Animated full-spectrum rainbow flowing across borders, waves & gauges"
            }
            Self::MidnightCobalt => "Cool cobalt-indigo telemetry deck with crisp ice-cyan accents",
            Self::ObsidianAmber => "Retro phosphor terminal in dark obsidian and molten gold",
            Self::NordicFrost => "Calm arctic slate palette with crisp frost and aurora tones",
            Self::TwilightRose => "Velvet twilight plum paired with warm blossom highlights",
            Self::MochaLavender => "Soft pastel lavender and pistachio on deep mocha night",
            Self::CrimsonForge => "Dark volcanic iron with ember highlights and warm ivory",
            Self::PhosphorMono => "Minimalist high-contrast monochrome instrument display",
        }
    }

    pub(super) fn index(self) -> usize {
        Self::ALL
            .iter()
            .position(|&candidate| candidate == self)
            .unwrap_or(0)
    }

    pub(super) fn palette(self) -> ThemePalette {
        match self {
            Self::CremlynForest => ThemePalette {
                canvas: Color::Rgb(4, 24, 21),
                forest: Color::Rgb(1, 62, 55),
                border: Color::Rgb(34, 122, 108),
                butter: Color::Rgb(255, 239, 179),
                sage: Color::Rgb(134, 176, 166),
                mint: Color::Rgb(92, 201, 154),
                amber: Color::Rgb(242, 193, 102),
                coral: Color::Rgb(232, 116, 97),
            },
            Self::WineSand => ThemePalette {
                canvas: Color::Rgb(44, 4, 14),
                forest: Color::Rgb(127, 1, 31),
                border: Color::Rgb(172, 56, 82),
                butter: Color::Rgb(245, 235, 208),
                sage: Color::Rgb(210, 178, 166),
                mint: Color::Rgb(176, 218, 182),
                amber: Color::Rgb(246, 204, 118),
                coral: Color::Rgb(252, 112, 128),
            },
            Self::CoolTealIce => ThemePalette {
                canvas: Color::Rgb(4, 34, 48),
                forest: Color::Rgb(6, 78, 108),
                border: Color::Rgb(0, 150, 199),
                butter: Color::Rgb(241, 250, 254),
                sage: Color::Rgb(172, 216, 234),
                mint: Color::Rgb(190, 248, 242),
                amber: Color::Rgb(252, 214, 122),
                coral: Color::Rgb(250, 120, 130),
            },
            Self::BlackLime => ThemePalette {
                canvas: Color::Rgb(0, 0, 0),
                forest: Color::Rgb(22, 30, 8),
                border: Color::Rgb(104, 146, 30),
                butter: Color::Rgb(198, 255, 52),
                sage: Color::Rgb(158, 178, 128),
                mint: Color::Rgb(156, 242, 92),
                amber: Color::Rgb(250, 214, 72),
                coral: Color::Rgb(255, 96, 96),
            },
            Self::ObsidianSunburst => ThemePalette {
                canvas: Color::Rgb(22, 8, 32),
                forest: Color::Rgb(60, 25, 80),
                border: Color::Rgb(128, 74, 164),
                butter: Color::Rgb(255, 235, 85),
                sage: Color::Rgb(194, 168, 216),
                mint: Color::Rgb(142, 226, 188),
                amber: Color::Rgb(255, 194, 82),
                coral: Color::Rgb(248, 108, 134),
            },
            Self::EspressoMango => ThemePalette {
                canvas: Color::Rgb(44, 31, 20),
                forest: Color::Rgb(76, 52, 32),
                border: Color::Rgb(178, 114, 44),
                butter: Color::Rgb(255, 241, 214),
                sage: Color::Rgb(204, 182, 156),
                mint: Color::Rgb(156, 218, 142),
                amber: Color::Rgb(255, 159, 28),
                coral: Color::Rgb(238, 102, 86),
            },
            Self::PrismRainbow => ThemePalette {
                canvas: Color::Rgb(10, 12, 16),
                forest: Color::Rgb(30, 34, 42),
                border: Color::Rgb(78, 214, 255),
                butter: Color::Rgb(255, 224, 92),
                sage: Color::Rgb(178, 186, 198),
                mint: Color::Rgb(86, 240, 154),
                amber: Color::Rgb(255, 152, 58),
                coral: Color::Rgb(255, 84, 112),
            },
            Self::MidnightCobalt => ThemePalette {
                canvas: Color::Rgb(7, 13, 28),
                forest: Color::Rgb(16, 32, 62),
                border: Color::Rgb(54, 96, 158),
                butter: Color::Rgb(182, 234, 255),
                sage: Color::Rgb(138, 168, 206),
                mint: Color::Rgb(86, 216, 206),
                amber: Color::Rgb(246, 198, 110),
                coral: Color::Rgb(242, 110, 126),
            },
            Self::ObsidianAmber => ThemePalette {
                canvas: Color::Rgb(13, 12, 11),
                forest: Color::Rgb(36, 30, 24),
                border: Color::Rgb(122, 98, 66),
                butter: Color::Rgb(255, 214, 128),
                sage: Color::Rgb(176, 164, 146),
                mint: Color::Rgb(152, 208, 132),
                amber: Color::Rgb(248, 168, 76),
                coral: Color::Rgb(236, 104, 88),
            },
            Self::NordicFrost => ThemePalette {
                canvas: Color::Rgb(22, 27, 36),
                forest: Color::Rgb(42, 52, 68),
                border: Color::Rgb(82, 104, 132),
                butter: Color::Rgb(228, 240, 250),
                sage: Color::Rgb(156, 174, 196),
                mint: Color::Rgb(136, 202, 198),
                amber: Color::Rgb(235, 203, 139),
                coral: Color::Rgb(218, 108, 118),
            },
            Self::TwilightRose => ThemePalette {
                canvas: Color::Rgb(22, 13, 24),
                forest: Color::Rgb(52, 26, 54),
                border: Color::Rgb(132, 74, 128),
                butter: Color::Rgb(255, 214, 228),
                sage: Color::Rgb(188, 154, 186),
                mint: Color::Rgb(134, 214, 184),
                amber: Color::Rgb(248, 192, 126),
                coral: Color::Rgb(242, 108, 136),
            },
            Self::MochaLavender => ThemePalette {
                canvas: Color::Rgb(20, 20, 32),
                forest: Color::Rgb(42, 42, 66),
                border: Color::Rgb(96, 100, 142),
                butter: Color::Rgb(206, 188, 255),
                sage: Color::Rgb(166, 174, 206),
                mint: Color::Rgb(160, 224, 164),
                amber: Color::Rgb(249, 202, 138),
                coral: Color::Rgb(242, 128, 150),
            },
            Self::CrimsonForge => ThemePalette {
                canvas: Color::Rgb(20, 10, 12),
                forest: Color::Rgb(54, 20, 24),
                border: Color::Rgb(138, 58, 64),
                butter: Color::Rgb(255, 224, 184),
                sage: Color::Rgb(188, 152, 150),
                mint: Color::Rgb(118, 202, 176),
                amber: Color::Rgb(248, 178, 92),
                coral: Color::Rgb(252, 106, 106),
            },
            Self::PhosphorMono => ThemePalette {
                canvas: Color::Rgb(10, 12, 12),
                forest: Color::Rgb(32, 36, 36),
                border: Color::Rgb(96, 102, 102),
                butter: Color::Rgb(242, 246, 246),
                sage: Color::Rgb(158, 166, 166),
                mint: Color::Rgb(206, 214, 214),
                amber: Color::Rgb(226, 206, 154),
                coral: Color::Rgb(228, 120, 120),
            },
        }
    }
}

thread_local! {
    static ACTIVE_THEME: std::cell::Cell<ThemeId> = const { std::cell::Cell::new(ThemeId::CremlynForest) };
}

#[inline]
pub(super) fn active_theme() -> ThemeId {
    ACTIVE_THEME.with(std::cell::Cell::get)
}

#[inline]
pub(super) fn set_active_theme(theme: ThemeId) {
    ACTIVE_THEME.with(|cell| cell.set(theme));
}

#[inline]
pub(super) fn palette() -> ThemePalette {
    active_theme().palette()
}

pub(super) fn color_hex(color: Color) -> String {
    match color {
        Color::Rgb(r, g, b) => format!("#{r:02X}{g:02X}{b:02X}"),
        _ => String::from("#------"),
    }
}
