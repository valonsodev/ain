use clap::Parser;

const COLOR_FORMAT_ERROR: &str = "expected a hex color in #rrggbb or #rrggbbaa format";

/// Screenshot, zoom and annotate the current Wayland output.
#[derive(Parser)]
#[command(
    name = "ain",
    version,
    after_help = "controls:
  scroll          zoom in/out around the cursor
  left-drag       pan
  right-drag      draw a path
  C               clear paths
  Ctrl+Z          undo path
  Ctrl+Shift+Z    redo path
  hold Ctrl       spotlight at cursor
  q / Esc         quit
  Ctrl+C          quit"
)]
pub(crate) struct Config {
    /// Color shown outside the screenshot (#rrggbb or #rrggbbaa; alpha below
    /// ff lets the live desktop show through)
    #[arg(long, alias = "bg", value_parser = parse_hex_color, default_value = "#1e1e1e")]
    pub(crate) background: [f32; 4],

    /// Color of drawn paths (#rrggbb or #rrggbbaa)
    #[arg(long, alias = "path-color", value_parser = parse_hex_color, default_value = "#f44336")]
    pub(crate) line_color: [f32; 4],

    /// Spotlight radius in logical pixels
    #[arg(long, value_parser = parse_positive_f32, default_value_t = 140.0)]
    pub(crate) spotlight_radius: f32,

    /// Width of the soft edge around the spotlight, in logical pixels
    #[arg(long, value_parser = parse_positive_f32, default_value_t = 90.0)]
    pub(crate) spotlight_feather: f32,

    /// Brightness outside the spotlight, from 0 (black) to 1 (no dimming)
    #[arg(long, value_parser = parse_unit_f32, default_value_t = 0.25)]
    pub(crate) spotlight_floor: f32,
}

pub(crate) fn parse_args() -> Config {
    Config::parse()
}

fn parse_hex_color(s: &str) -> Result<[f32; 4], String> {
    let hex = s.trim().trim_start_matches('#');
    if !matches!(hex.len(), 6 | 8) || !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(COLOR_FORMAT_ERROR.to_string());
    }

    let channel = |i: usize| {
        u8::from_str_radix(&hex[i..i + 2], 16)
            .map(|b| b as f32 / 255.0)
            .map_err(|_| COLOR_FORMAT_ERROR.to_string())
    };
    let alpha = if hex.len() == 8 { channel(6)? } else { 1.0 };
    Ok([channel(0)?, channel(2)?, channel(4)?, alpha])
}

fn parse_positive_f32(s: &str) -> Result<f32, String> {
    match s.parse::<f32>() {
        Ok(v) if v > 0.0 && v.is_finite() => Ok(v),
        _ => Err("expected a finite positive number".to_string()),
    }
}

fn parse_unit_f32(s: &str) -> Result<f32, String> {
    match s.parse::<f32>() {
        Ok(v) if (0.0..=1.0).contains(&v) => Ok(v),
        _ => Err("expected a finite number from 0 to 1".to_string()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_hex_colors() {
        assert_eq!(parse_hex_color("#ff0000"), Ok([1.0, 0.0, 0.0, 1.0]));
        assert_eq!(parse_hex_color("00ff0000"), Ok([0.0, 1.0, 0.0, 0.0]));
        assert!(parse_hex_color("#fff").is_err());
        assert!(parse_hex_color("#gg0000").is_err());
        // Multi-byte input must not panic on a non-char-boundary slice.
        assert!(parse_hex_color("aé123").is_err());
    }

    #[test]
    fn parses_numeric_ranges() {
        assert_eq!(parse_positive_f32("2.5"), Ok(2.5));
        assert!(parse_positive_f32("0").is_err());
        assert!(parse_positive_f32("inf").is_err());
        assert_eq!(parse_unit_f32("1"), Ok(1.0));
        assert!(parse_unit_f32("1.1").is_err());
        assert!(parse_unit_f32("NaN").is_err());
    }
}
