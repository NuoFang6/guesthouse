//! A machine's icon: a glyph on a tile filled with one of the theme's colours. Each kind of machine
//! starts with its own, and the user can pick another glyph and colour for each machine. The glyphs
//! are plain line drawings of things, never an OS maker's logo.
//!
//! The colours are the Light theme's, in Dark too, so a machine looks the same in both.

/// What a machine's glyph shows.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum MachineGlyph {
    #[default]
    Window,
    Terminal,
    Phone,
    Display,
    Disc,
    Gamepad,
    Briefcase,
    Code,
    Flask,
    Film,
    Music,
    Globe,
    Server,
    Shield,
}

/// A tile's colour.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum MachineTint {
    #[default]
    Blue,
    Sky,
    Teal,
    Green,
    Yellow,
    Peach,
    Red,
    Pink,
    Mauve,
    Lavender,
}

/// What kind of machine it is, which picks the icon it starts with.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum GuestKind {
    #[default]
    Windows,
    Linux,
    Android,
    MacOs,
    /// A machine that boots the disc it is given.
    Plain,
}

/// A machine's glyph and colour.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct MachineIcon {
    pub glyph: MachineGlyph,
    pub tint: MachineTint,
}

/// The tile's highlight and the glyph's lines, in a 16-unit box.
const STROKE: f32 = 1.4;

impl MachineGlyph {
    /// In the order the picker shows them: the kinds' own first, then the rest.
    pub const ALL: [Self; 14] = [
        Self::Window,
        Self::Terminal,
        Self::Phone,
        Self::Display,
        Self::Disc,
        Self::Gamepad,
        Self::Briefcase,
        Self::Code,
        Self::Flask,
        Self::Film,
        Self::Music,
        Self::Globe,
        Self::Server,
        Self::Shield,
    ];

    /// The word a machine's file keeps it by.
    pub fn id(self) -> &'static str {
        match self {
            Self::Window => "window",
            Self::Terminal => "terminal",
            Self::Phone => "phone",
            Self::Display => "display",
            Self::Disc => "disc",
            Self::Gamepad => "gamepad",
            Self::Briefcase => "briefcase",
            Self::Code => "code",
            Self::Flask => "flask",
            Self::Film => "film",
            Self::Music => "music",
            Self::Globe => "globe",
            Self::Server => "server",
            Self::Shield => "shield",
        }
    }

    pub fn from_id(id: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|glyph| glyph.id() == id)
    }

    /// What a screen reader says for its button in the picker.
    pub fn label(self) -> &'static str {
        match self {
            Self::Window => "Window",
            Self::Terminal => "Terminal",
            Self::Phone => "Phone",
            Self::Display => "Display",
            Self::Disc => "Disc",
            Self::Gamepad => "Gamepad",
            Self::Briefcase => "Briefcase",
            Self::Code => "Code",
            Self::Flask => "Flask",
            Self::Film => "Film",
            Self::Music => "Music",
            Self::Globe => "Globe",
            Self::Server => "Server",
            Self::Shield => "Shield",
        }
    }

    /// Its lines, as SVG path data in a 16-unit box, drawn with a stroke and no fill.
    fn path(self) -> &'static str {
        match self {
            Self::Window => {
                "M2.5 2.5h11a1 1 0 0 1 1 1v9a1 1 0 0 1-1 1h-11a1 1 0 0 1-1-1v-9a1 1 0 0 1 1-1zM1.5 6h13"
            }
            Self::Terminal => {
                "M2.5 2.5h11a1 1 0 0 1 1 1v9a1 1 0 0 1-1 1h-11a1 1 0 0 1-1-1v-9a1 1 0 0 1 1-1zM4.5 6l2 2-2 2M8.5 10.5h3"
            }
            Self::Phone => {
                "M5.5 1.5h5a1.5 1.5 0 0 1 1.5 1.5v10a1.5 1.5 0 0 1-1.5 1.5h-5A1.5 1.5 0 0 1 4 13V3a1.5 1.5 0 0 1 1.5-1.5zM7 12.5h2"
            }
            Self::Display => {
                "M2.5 2.5h11a1 1 0 0 1 1 1V10a1 1 0 0 1-1 1h-11a1 1 0 0 1-1-1V3.5a1 1 0 0 1 1-1zM8 11v2.5M5 13.5h6"
            }
            Self::Disc => {
                "M8 1.5a6.5 6.5 0 1 1 0 13 6.5 6.5 0 0 1 0-13zM8 6.3a1.7 1.7 0 1 1 0 3.4 1.7 1.7 0 0 1 0-3.4z"
            }
            Self::Gamepad => {
                "M5 4.5h6a3.5 3.5 0 0 1 3.4 4.3l-.6 2.4a1.6 1.6 0 0 1-2.7.7L9.5 10.3h-3l-1.6 1.6a1.6 1.6 0 0 1-2.7-.7l-.6-2.4A3.5 3.5 0 0 1 5 4.5zM5 6.8v2.4M3.8 8h2.4M10.7 7.3h.01M12 8.6h.01"
            }
            Self::Briefcase => {
                "M2.5 4.5h11a1 1 0 0 1 1 1v7a1 1 0 0 1-1 1h-11a1 1 0 0 1-1-1v-7a1 1 0 0 1 1-1zM5.5 4.5V3a1 1 0 0 1 1-1h3a1 1 0 0 1 1 1v1.5M1.5 8.5h13"
            }
            Self::Code => "M5.5 4.5 2 8l3.5 3.5M10.5 4.5 14 8l-3.5 3.5M9.2 3.2l-2.4 9.6",
            Self::Flask => {
                "M5.8 1.5h4.4M6.8 1.5v4.2L2.6 12.8a1.2 1.2 0 0 0 1 1.7h8.8a1.2 1.2 0 0 0 1-1.7L9.2 5.7V1.5M4.3 10h7.4"
            }
            Self::Film => {
                "M2.5 2.5h11a1 1 0 0 1 1 1v9a1 1 0 0 1-1 1h-11a1 1 0 0 1-1-1v-9a1 1 0 0 1 1-1zM4.5 2.5v11M11.5 2.5v11M1.5 6h3M1.5 10h3M11.5 6h3M11.5 10h3"
            }
            Self::Music => {
                "M6 12.5V3.5l7-1.5v9M6 6l7-1.5M6 12.5a1.8 1.8 0 1 1-3.6 0 1.8 1.8 0 0 1 3.6 0zM13 11a1.8 1.8 0 1 1-3.6 0 1.8 1.8 0 0 1 3.6 0z"
            }
            Self::Globe => {
                "M8 1.5a6.5 6.5 0 1 1 0 13 6.5 6.5 0 0 1 0-13zM1.5 8h13M8 1.5c1.8 1.8 2.7 4 2.7 6.5S9.8 12.7 8 14.5M8 1.5C6.2 3.3 5.3 5.5 5.3 8s.9 4.7 2.7 6.5"
            }
            Self::Server => {
                "M3 2h10a1 1 0 0 1 1 1v3a1 1 0 0 1-1 1H3a1 1 0 0 1-1-1V3a1 1 0 0 1 1-1zM3 9h10a1 1 0 0 1 1 1v3a1 1 0 0 1-1 1H3a1 1 0 0 1-1-1v-3a1 1 0 0 1 1-1zM4.5 4.5h.01M4.5 11.5h.01M7 4.5h4.5M7 11.5h4.5"
            }
            Self::Shield => "M8 1.5 13.5 3.5v4c0 3.3-2.3 5.9-5.5 7-3.2-1.1-5.5-3.7-5.5-7v-4z",
        }
    }
}

impl MachineTint {
    pub const ALL: [Self; 10] = [
        Self::Blue,
        Self::Sky,
        Self::Teal,
        Self::Green,
        Self::Yellow,
        Self::Peach,
        Self::Red,
        Self::Pink,
        Self::Mauve,
        Self::Lavender,
    ];

    /// The word a machine's file keeps it by.
    pub fn id(self) -> &'static str {
        match self {
            Self::Blue => "blue",
            Self::Sky => "sky",
            Self::Teal => "teal",
            Self::Green => "green",
            Self::Yellow => "yellow",
            Self::Peach => "peach",
            Self::Red => "red",
            Self::Pink => "pink",
            Self::Mauve => "mauve",
            Self::Lavender => "lavender",
        }
    }

    pub fn from_id(id: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|tint| tint.id() == id)
    }

    /// What a screen reader says for its button in the picker.
    pub fn label(self) -> &'static str {
        match self {
            Self::Blue => "Blue",
            Self::Sky => "Sky",
            Self::Teal => "Teal",
            Self::Green => "Green",
            Self::Yellow => "Yellow",
            Self::Peach => "Peach",
            Self::Red => "Red",
            Self::Pink => "Pink",
            Self::Mauve => "Mauve",
            Self::Lavender => "Lavender",
        }
    }

    /// The tile's fill, the Light theme's colour of that name.
    pub fn rgb(self) -> u32 {
        match self {
            Self::Blue => 0x1e66f5,
            Self::Sky => 0x04a5e5,
            Self::Teal => 0x179299,
            Self::Green => 0x40a02b,
            Self::Yellow => 0xdf8e1d,
            Self::Peach => 0xfe640b,
            Self::Red => 0xd20f39,
            Self::Pink => 0xea76cb,
            Self::Mauve => 0x8839ef,
            Self::Lavender => 0x7287fd,
        }
    }

    /// The glyph's colour on the tile: white, but dark on yellow, where white would hardly show.
    pub fn glyph_rgb(self) -> u32 {
        match self {
            Self::Yellow => 0x4c4f69,
            _ => 0xffffff,
        }
    }
}

impl MachineIcon {
    /// The icon a machine of this kind starts with.
    pub fn default_for(kind: GuestKind) -> Self {
        let (glyph, tint) = match kind {
            GuestKind::Windows => (MachineGlyph::Window, MachineTint::Blue),
            GuestKind::Linux => (MachineGlyph::Terminal, MachineTint::Peach),
            GuestKind::Android => (MachineGlyph::Phone, MachineTint::Green),
            GuestKind::MacOs => (MachineGlyph::Display, MachineTint::Lavender),
            GuestKind::Plain => (MachineGlyph::Disc, MachineTint::Teal),
        };
        Self { glyph, tint }
    }

    /// The icon a machine's file asks for, by the words it keeps them by. What it leaves out, or names
    /// in a word this build doesn't know, is the kind's own.
    pub fn chosen(kind: GuestKind, glyph: Option<&str>, tint: Option<&str>) -> Self {
        let own = Self::default_for(kind);
        Self {
            glyph: glyph.and_then(MachineGlyph::from_id).unwrap_or(own.glyph),
            tint: tint.and_then(MachineTint::from_id).unwrap_or(own.tint),
        }
    }

    /// The whole tile as an SVG picture `size` points wide: the fill with a soft light at its top, and
    /// the glyph. `corner` is its corners' radius of 32: 9 is the tile's own, 16 makes it round.
    pub fn tile_svg(self, size: f32, corner: f32) -> String {
        let fill = self.tint.rgb();
        let ink = self.tint.glyph_rgb();
        let path = self.glyph.path();
        format!(
            "<svg xmlns='http://www.w3.org/2000/svg' width='{size}' height='{size}' viewBox='0 0 32 32'>\
             <defs><linearGradient id='l' x1='0' y1='0' x2='0' y2='1'>\
             <stop offset='0' stop-color='#ffffff' stop-opacity='0.22'/>\
             <stop offset='1' stop-color='#ffffff' stop-opacity='0'/></linearGradient></defs>\
             <rect width='32' height='32' rx='{corner}' fill='#{fill:06x}'/>\
             <rect width='32' height='32' rx='{corner}' fill='url(#l)'/>\
             <g transform='translate(7 7) scale(1.125)' fill='none' stroke='#{ink:06x}' stroke-width='{STROKE}' \
             stroke-linecap='round' stroke-linejoin='round'><path d='{path}'/></g></svg>"
        )
    }
}

/// The glyph alone, in one colour on nothing, for the picker's buttons: drawn three times the size
/// it shows at, as the tile is.
pub fn glyph_svg(glyph: MachineGlyph, rgb: u32) -> String {
    let path = glyph.path();
    format!(
        "<svg xmlns='http://www.w3.org/2000/svg' width='48' height='48' viewBox='0 0 16 16'>\
         <path d='{path}' fill='none' stroke='#{rgb:06x}' stroke-width='{STROKE}' \
         stroke-linecap='round' stroke-linejoin='round'/></svg>"
    )
}
