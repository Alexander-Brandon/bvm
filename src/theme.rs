//! Themes: TOML files with a palette, UI keys and syntax keys.
//!
//! A key falls back to its parent: `keyword.function` uses `keyword` until a theme
//! sets it, and `statusline.insert` uses `statusline`. Syntax keys are tree-sitter
//! capture names, so a theme needs no per-language entries.

use std::collections::HashMap;
use std::path::Path;

use ratatui_core::style::{Color, Modifier, Style};

/// Themes shipped in the binary. A file of the same name in the themes folder wins.
const BUILTIN: &[(&str, &str)] = &[
    ("default", include_str!("../runtime/themes/default.toml")),
    ("terminal", include_str!("../runtime/themes/terminal.toml")),
];

#[derive(Debug, Clone, Default)]
pub struct Theme {
    pub name: String,
    ui: HashMap<String, Style>,
    syntax: HashMap<String, Style>,
    /// Style of the text area: `background` and `foreground`.
    pub base: Style,
    /// What it was read from, for the theme page to change.
    pub(crate) table: toml::Table,
    /// The file's text, for saving to keep its comments.
    pub(crate) text: String,
    pub(crate) origin: Origin,
}

/// Where a theme was read from.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) enum Origin {
    /// mmte itself, or a plugin.
    #[default]
    BuiltIn,
    /// The themes folder.
    File,
    /// Nowhere: a copy that isn't saved.
    New,
}

/// A plugin's theme: the plugin, the theme's name and its text.
pub(crate) type PluginTheme = (&'static str, &'static str, &'static str);

/// Older capture names some grammars' queries still use, and the names themes style.
const CAPTURE_ALIASES: &[(&str, &str)] = &[
    ("method", "function.method"),
    ("parameter", "variable.parameter"),
    ("field", "variable.member"),
    ("namespace", "module"),
    ("include", "keyword.import"),
    ("import", "keyword.import"),
    ("repeat", "keyword.repeat"),
    ("conditional", "keyword.conditional"),
    ("exception", "keyword.exception"),
    ("preproc", "keyword.directive"),
    ("define", "keyword.directive"),
    ("escape", "string.escape"),
    ("delimiter", "punctuation.delimiter"),
    ("float", "number.float"),
    ("symbol", "string.special.symbol"),
    ("text.title", "markup.heading"),
    ("text.strong", "markup.strong"),
    ("text.emphasis", "markup.italic"),
    ("text.literal", "markup.raw"),
    ("text.uri", "markup.link.url"),
    ("text.reference", "markup.link.label"),
    ("text.quote", "markup.quote"),
    // CSS at-rules.
    ("charset", "keyword.directive"),
    ("keyframes", "keyword.directive"),
    ("media", "keyword.directive"),
    ("supports", "keyword.directive"),
];

impl Theme {
    pub fn builtin_names() -> impl Iterator<Item = &'static str> {
        BUILTIN.iter().map(|(n, _)| *n)
    }

    /// The theme called `name`: `themes_dir/<name>.toml` if it exists, else a built-in one.
    pub fn load(name: &str, themes_dir: Option<&Path>) -> Result<Theme, String> {
        Theme::find(name, themes_dir, &[])
    }

    /// [`Theme::load`], then among the plugins' themes.
    pub(crate) fn find(name: &str, themes_dir: Option<&Path>, plugins: &[PluginTheme]) -> Result<Theme, String> {
        if let Some(dir) = themes_dir {
            let path = dir.join(format!("{name}.toml"));
            if let Ok(text) = std::fs::read_to_string(&path) {
                let mut theme = Theme::parse(name, &text).map_err(|e| format!("{}: {e}", path.display()))?;
                theme.origin = Origin::File;
                return Ok(theme);
            }
        }
        let mut all = BUILTIN
            .iter()
            .copied()
            .chain(plugins.iter().map(|(_, n, text)| (*n, *text)));
        match all.find(|(n, _)| *n == name) {
            Some((_, text)) => Theme::parse(name, text),
            None => Err(format!("no theme called {name:?}")),
        }
    }

    pub fn parse(name: &str, text: &str) -> Result<Theme, String> {
        let table: toml::Table = text.parse().map_err(|e: toml::de::Error| e.message().to_string())?;
        let mut theme = Theme::from_table(name, table)?;
        theme.text = text.to_string();
        Ok(theme)
    }

    pub(crate) fn from_table(name: &str, table: toml::Table) -> Result<Theme, String> {
        let mut palette = HashMap::new();
        if let Some(p) = table.get("palette") {
            let p = p.as_table().ok_or("[palette] must be a table")?;
            for (k, v) in p {
                let s = v
                    .as_str()
                    .ok_or_else(|| format!("palette.{k} must be a colour string"))?;
                palette.insert(
                    k.clone(),
                    parse_color(s, &HashMap::new()).map_err(|e| format!("palette.{k}: {e}"))?,
                );
            }
        }
        let mut theme = Theme {
            name: name.to_string(),
            ..Theme::default()
        };
        for (section, map) in [("ui", &mut theme.ui), ("syntax", &mut theme.syntax)] {
            let Some(t) = table.get(section) else { continue };
            let t = t.as_table().ok_or_else(|| format!("[{section}] must be a table"))?;
            for (k, v) in t {
                let style = parse_style(v, &palette).map_err(|e| format!("{section}.{k}: {e}"))?;
                map.insert(k.clone(), style);
            }
        }
        // `background` and `foreground` are colours; a plain colour elsewhere is a foreground.
        let colour = |key: &str| theme.ui.get(key).and_then(|s| s.fg);
        if let Some(bg) = colour("background") {
            theme.base = theme.base.bg(bg);
        }
        if let Some(fg) = colour("foreground") {
            theme.base = theme.base.fg(fg);
        }
        for key in table.keys() {
            if !matches!(key.as_str(), "palette" | "ui" | "syntax") {
                return Err(format!("unknown section [{key}]"));
            }
        }
        theme.table = table;
        Ok(theme)
    }

    /// A UI style, falling back through parent keys; empty if none is set.
    pub fn ui(&self, key: &str) -> Style {
        lookup(&self.ui, key).unwrap_or_default()
    }

    /// A `[ui]` key, else a syntax one, else plain: for styles plugins name.
    pub fn named(&self, key: &str) -> Style {
        lookup(&self.ui, key).or_else(|| self.syntax(key)).unwrap_or_default()
    }

    /// Style for a capture name, or `None` when the theme leaves it plain.
    pub fn syntax(&self, capture: &str) -> Option<Style> {
        lookup(&self.syntax, capture).or_else(|| {
            // Try the modern name for an older capture, keeping any suffix.
            CAPTURE_ALIASES.iter().find_map(|(old, new)| {
                let rest = capture.strip_prefix(old)?;
                if !rest.is_empty() && !rest.starts_with('.') {
                    return None;
                }
                lookup(&self.syntax, &format!("{new}{rest}"))
            })
        })
    }
}

fn lookup(map: &HashMap<String, Style>, key: &str) -> Option<Style> {
    let mut key = key;
    loop {
        if let Some(s) = map.get(key) {
            return Some(*s);
        }
        key = &key[..key.rfind('.')?];
    }
}

/// A colour as a theme file has it: `#rrggbb`, or a terminal colour's name.
pub(crate) fn color_text(c: Color) -> String {
    match c {
        Color::Rgb(r, g, b) => format!("#{r:02x}{g:02x}{b:02x}"),
        Color::Reset => "default".into(),
        c => c.to_string().to_lowercase(),
    }
}

fn parse_style(v: &toml::Value, palette: &HashMap<String, Color>) -> Result<Style, String> {
    if let Some(s) = v.as_str() {
        return Ok(Style::new().fg(parse_color(s, palette)?));
    }
    let t = v.as_table().ok_or("expected a colour or a table")?;
    let mut style = Style::new();
    for (k, v) in t {
        match k.as_str() {
            "fg" | "bg" => {
                let c = parse_color(v.as_str().ok_or_else(|| format!("{k} must be a string"))?, palette)?;
                style = if k == "fg" { style.fg(c) } else { style.bg(c) };
            }
            "bold" | "italic" | "dim" | "reverse" | "strikethrough" | "underline" => {
                // `underline` may name a kind ("curl", "dotted"); the terminal backend
                // draws every kind as a plain underline for now.
                let on = v.as_bool().unwrap_or_else(|| v.as_str().is_some());
                let m = match k.as_str() {
                    "bold" => Modifier::BOLD,
                    "italic" => Modifier::ITALIC,
                    "dim" => Modifier::DIM,
                    "reverse" => Modifier::REVERSED,
                    "strikethrough" => Modifier::CROSSED_OUT,
                    _ => Modifier::UNDERLINED,
                };
                style = if on {
                    style.add_modifier(m)
                } else {
                    style.remove_modifier(m)
                };
            }
            _ => return Err(format!("unknown style key {k:?}")),
        }
    }
    Ok(style)
}

fn parse_color(s: &str, palette: &HashMap<String, Color>) -> Result<Color, String> {
    if let Some(c) = palette.get(s) {
        return Ok(*c);
    }
    if let Some(hex) = s.strip_prefix('#') {
        if hex.len() == 6 {
            if let Ok(v) = u32::from_str_radix(hex, 16) {
                return Ok(Color::Rgb((v >> 16) as u8, (v >> 8) as u8, v as u8));
            }
        }
        return Err(format!("bad colour {s:?}"));
    }
    Ok(match s {
        "reset" | "default" | "none" => Color::Reset,
        "black" => Color::Black,
        "red" => Color::Red,
        "green" => Color::Green,
        "yellow" => Color::Yellow,
        "blue" => Color::Blue,
        "magenta" => Color::Magenta,
        "cyan" => Color::Cyan,
        "gray" => Color::Gray,
        "dark_gray" => Color::DarkGray,
        "light_red" => Color::LightRed,
        "light_green" => Color::LightGreen,
        "light_yellow" => Color::LightYellow,
        "light_blue" => Color::LightBlue,
        "light_magenta" => Color::LightMagenta,
        "light_cyan" => Color::LightCyan,
        "white" => Color::White,
        _ => {
            return Err(format!(
                "unknown colour {s:?}: use #rrggbb, a palette name or a terminal colour"
            ));
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builtins_parse() {
        for name in Theme::builtin_names() {
            Theme::load(name, None).unwrap();
        }
    }

    #[test]
    fn fallback_and_aliases() {
        let t = Theme::parse(
            "t",
            "[palette]\nm = \"#c6a0f6\"\n[ui]\nbackground = \"#000000\"\nstatusline = { bg = \"m\" }\n\
             [syntax]\nkeyword = { fg = \"m\", bold = true }\n\"markup.heading\" = \"red\"\n",
        )
        .unwrap();
        let m = Color::Rgb(0xc6, 0xa0, 0xf6);
        assert_eq!(t.syntax("keyword.function.builtin").unwrap().fg, Some(m));
        assert!(
            t.syntax("keyword.return")
                .unwrap()
                .add_modifier
                .contains(Modifier::BOLD)
        );
        assert_eq!(t.syntax("text.title").unwrap().fg, Some(Color::Red));
        assert_eq!(t.syntax("variable"), None);
        assert_eq!(t.ui("statusline.insert").bg, Some(m));
        assert_eq!(t.base.bg, Some(Color::Rgb(0, 0, 0)));
        assert!(Theme::parse("t", "[ui]\nx = \"nocolour\"").is_err());
        assert!(Theme::parse("t", "[colours]\n").is_err());
    }
}
