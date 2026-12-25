//! The built-in themes of the color models, by name: what the
//! configuration can name and the web UI lists.  A theme is a wallpaper
//! and a palette for every screen; both are the UI's
//! (`opendeskphone_ui::wallpaper`, whose tests hold this list to its own).

/// The theme when none is chosen.
pub const DEFAULT_THEME: &str = "tides";

/// One built-in theme: its name in the configuration, the name shown,
/// and the category it is listed under.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ThemeName {
    pub id: &'static str,
    pub name: &'static str,
    pub category: &'static str,
}

const fn w(id: &'static str, name: &'static str, category: &'static str) -> ThemeName {
    ThemeName { id, name, category }
}

/// Every built-in theme, grouped by category, in the order the phone
/// lists the categories.  The default is [`DEFAULT_THEME`].
pub const THEMES: [ThemeName; 42] = [
    w("dusk", "Dusk", "Gradients"),
    w("aurora", "Aurora", "Gradients"),
    w("deep-sea", "Deep Sea", "Gradients"),
    w("slate", "Slate", "Gradients"),
    w("nebula", "Nebula", "Gradients"),
    w("sunrise", "Sunrise", "Gradients"),
    w("mist", "Mist", "Gradients"),
    w("harbor", "Harbor", "Modern"),
    w("evergreen", "Evergreen", "Modern"),
    w("merlot", "Merlot", "Modern"),
    w("graphite", "Graphite", "Modern"),
    w("amethyst", "Amethyst", "Modern"),
    w("ember", "Ember", "Modern"),
    w("lagoon", "Lagoon", "Modern"),
    w("slant", "Slant", "Modern"),
    w("prism", "Prism", "Modern"),
    w("glacier", "Glacier", "Modern"),
    w("summit", "Summit", "Modern"),
    w("pinpoint", "Pinpoint", "Modern"),
    w("eclipse", "Eclipse", "Modern"),
    w("black", "Black", "Solid Colors"),
    w("charcoal", "Charcoal", "Solid Colors"),
    w("navy", "Navy", "Solid Colors"),
    w("forest", "Forest", "Solid Colors"),
    w("stone", "Stone", "Solid Colors"),
    w("regatta", "Regatta", "Motion Wallpapers"),
    w("bokeh", "Bokeh", "Motion Wallpapers"),
    w("fizz", "Fizz", "Motion Wallpapers"),
    w("lanterns", "Lanterns", "Motion Wallpapers"),
    w("orbit", "Orbit", "Motion Wallpapers"),
    w("pebbles", "Pebbles", "Motion Wallpapers"),
    w("tides", "Tides", "Motion Wallpapers"),
    w("dunes", "Dunes", "Motion Wallpapers"),
    w("drift", "Drift", "Motion Wallpapers"),
    w("houndstooth", "Houndstooth", "Patterns"),
    w("herringbone", "Herringbone", "Patterns"),
    w("chevron", "Chevron", "Patterns"),
    w("tartan", "Tartan", "Patterns"),
    w("argyle", "Argyle", "Patterns"),
    w("polka", "Polka", "Patterns"),
    w("pinstripe", "Pinstripe", "Patterns"),
    w("hot-dog-stand", "Hot Dog Stand", "Patterns"),
];
