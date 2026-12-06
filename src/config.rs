use std::path::PathBuf;

/// Visual configuration loaded from `~/.config/colorsnap/colors.conf`.
#[derive(Debug, Clone, Copy)]
pub struct OverlayStyle {
    /// Border color in `[R, G, B, A]`.
    pub border_rgba: [u8; 4],
    /// Border thickness in pixels.
    pub border_width: f32,
    /// Corner radius in pixels.
    pub corner_radius: f32,
    /// Outer glow radius in pixels.
    pub glow_radius: f32,
    /// Peak opacity of the outer glow (0.0..=1.0).
    pub glow_intensity: f32,
}

impl Default for OverlayStyle {
    fn default() -> Self {
        Self {
            border_rgba: [255, 255, 255, 255],
            border_width: 2.0,
            corner_radius: 6.0,
            glow_radius: 28.0,
            glow_intensity: 0.65,
        }
    }
}

impl OverlayStyle {
    /// Load style from `~/.config/colorsnap/colors.conf` (or `$XDG_CONFIG_HOME/colorsnap/colors.conf`).
    /// Falls back to defaults if the file is missing or cannot be parsed.
    pub fn load() -> Self {
        let mut style = Self::default();
        if let Some(path) = config_path() {
            if let Ok(contents) = std::fs::read_to_string(path) {
                if let Some(rgba) = parse_colors_conf(&contents) {
                    style.border_rgba = rgba;
                }
            }
        }
        style
    }
}

fn config_path() -> Option<PathBuf> {
    if let Some(xdg) = std::env::var_os("XDG_CONFIG_HOME") {
        if !xdg.is_empty() {
            return Some(PathBuf::from(xdg).join("colorsnap").join("colors.conf"));
        }
    }
    std::env::var_os("HOME").map(|h| {
        PathBuf::from(h)
            .join(".config")
            .join("colorsnap")
            .join("colors.conf")
    })
}

/// Parse a border color from `colors.conf`.
/// Supports:
/// - `border = #RRGGBB` / `border = #RRGGBBAA` / `border_color = 0xRRGGBB`
/// - A standalone hex color like `#RRGGBB` or `RRGGBB`
/// - `//` comments, or `#` comments that aren't 6/8-digit hex codes
pub fn parse_colors_conf(contents: &str) -> Option<[u8; 4]> {
    for raw_line in contents.lines() {
        let line = raw_line.split("//").next().unwrap_or("").trim();
        if line.is_empty() {
            continue;
        }

        // Key = value format
        if let Some((key, val)) = line.split_once('=') {
            let key = key.trim().to_ascii_lowercase();
            if matches!(key.as_str(), "border" | "border_color" | "color") {
                let val = val.split_whitespace().next().unwrap_or("");
                if let Some(rgba) = parse_hex_color(val) {
                    return Some(rgba);
                }
            }
            continue;
        }

        // Bare hex color on a line (ignore `# comment` lines that aren't valid hex colors)
        let token = line.split_whitespace().next().unwrap_or("");
        if let Some(rgba) = parse_hex_color(token) {
            return Some(rgba);
        }
    }
    None
}

pub fn parse_hex_color(s: &str) -> Option<[u8; 4]> {
    let hex = s
        .trim()
        .strip_prefix('#')
        .or_else(|| s.trim().strip_prefix("0x"))
        .or_else(|| s.trim().strip_prefix("0X"))
        .unwrap_or(s.trim());

    match hex.len() {
        6 => {
            let r = u8::from_str_radix(&hex[0..2], 16).ok()?;
            let g = u8::from_str_radix(&hex[2..4], 16).ok()?;
            let b = u8::from_str_radix(&hex[4..6], 16).ok()?;
            Some([r, g, b, 255])
        }
        8 => {
            let r = u8::from_str_radix(&hex[0..2], 16).ok()?;
            let g = u8::from_str_radix(&hex[2..4], 16).ok()?;
            let b = u8::from_str_radix(&hex[4..6], 16).ok()?;
            let a = u8::from_str_radix(&hex[6..8], 16).ok()?;
            Some([r, g, b, a])
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_parse_colors_conf() {
        assert_eq!(
            parse_colors_conf("# comment\nborder = #cba6f7\n"),
            Some([0xcb, 0xa6, 0xf7, 255])
        );
        assert_eq!(
            parse_colors_conf("// comment\n#89b4fa80\n"),
            Some([0x89, 0xb4, 0xfa, 0x80])
        );
        assert_eq!(
            parse_colors_conf("border_color = 0xf38ba8 // inline"),
            Some([0xf3, 0x8b, 0xa8, 255])
        );
        assert_eq!(parse_colors_conf("# just a comment\n"), None);
    }
}
