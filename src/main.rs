mod capture;
mod clipboard;
mod config;
mod image_ops;
mod overlay;

use anyhow::{Context, Result};
use clap::Parser;
use std::io::Write;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

#[derive(Parser, Debug)]
#[command(
    name = "colorsnap",
    version,
    about = "Fast Wayland screenshot tool: freezes screen in B&W, reveals selection in color, copies to clipboard"
)]
struct Cli {
    /// Save screenshot to this directory in addition to copying to clipboard
    /// (defaults to ~/Pictures/Screenshots if flag is passed without a path)
    #[arg(
        short = 'o',
        long = "output-folder",
        num_args = 0..=1,
        default_missing_value = "~/Pictures/Screenshots"
    )]
    output_folder: Option<PathBuf>,

    /// Filename to use when saving with --output-folder
    #[arg(short = 'f', long = "filename")]
    filename: Option<String>,

    /// Output raw PNG bytes to stdout instead of copying to clipboard
    #[arg(short = 'r', long = "raw")]
    raw: bool,

    /// Blur the frozen black-and-white background (1 = light, 2 = medium, 3 = default)
    #[arg(
        short = 'b',
        long = "blur",
        num_args = 0..=1,
        default_missing_value = "3"
    )]
    blur: Option<u32>,

    /// Internal flag used to serve Wayland clipboard data in the background
    #[arg(long = "internal-serve-clipboard", hide = true)]
    internal_serve_clipboard: bool,
}

fn default_filename() -> String {
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    format!("screenshot_{secs}.png")
}

fn expand_tilde(path: PathBuf) -> Result<PathBuf> {
    if let Ok(rest) = path.strip_prefix("~") {
        let home = std::env::var_os("HOME").context("HOME environment variable is not set")?;
        return Ok(PathBuf::from(home).join(rest));
    }
    Ok(path)
}

fn blur_level_to_radius(level: Option<u32>) -> usize {
    match level {
        None | Some(0) => 0,
        Some(1) => 1,
        Some(2) => 3,
        Some(3) => 5,
        Some(n) => ((n as usize).saturating_mul(8) / 5).min(40),
    }
}

fn main() -> Result<()> {
    let cli = Cli::parse();

    if cli.internal_serve_clipboard {
        return clipboard::serve_clipboard_from_stdin();
    }

    // 1. Immediately capture all monitors (freezes screen state)
    let blur_radius = blur_level_to_radius(cli.blur);
    let captured = Arc::new(
        capture::capture_all_outputs(blur_radius).context("Failed to capture Wayland outputs")?,
    );

    // 2. Show frozen B&W overlay; dragging reveals original color
    let rect = match overlay::run_selection_overlay(Arc::clone(&captured))? {
        overlay::SelectionResult::Selected(rect) => rect,
        overlay::SelectionResult::Cancelled => std::process::exit(1),
    };

    // 3. Crop selected region from original color buffer & encode PNG
    let png_bytes = image_ops::crop_and_encode_png(&captured, rect)
        .context("Failed to crop and encode selection")?;

    if cli.raw {
        std::io::stdout()
            .write_all(&png_bytes)
            .context("Failed to write PNG to stdout")?;
        return Ok(());
    }

    // 4. Copy to Wayland clipboard
    clipboard::copy_png_to_clipboard(&png_bytes)?;

    // 5. Optionally save to disk if -o was provided
    if let Some(dir) = cli.output_folder {
        let dir = expand_tilde(dir)?;
        std::fs::create_dir_all(&dir)
            .with_context(|| format!("Failed to create output directory {}", dir.display()))?;
        let name = cli.filename.unwrap_or_else(default_filename);
        let full_path = dir.join(name);
        std::fs::write(&full_path, &png_bytes)
            .with_context(|| format!("Failed to write {}", full_path.display()))?;
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_output_folder_cli_parsing() {
        let cli = Cli::try_parse_from(["colorsnap"]).unwrap();
        assert_eq!(cli.output_folder, None);

        let cli = Cli::try_parse_from(["colorsnap", "-o"]).unwrap();
        assert_eq!(
            cli.output_folder,
            Some(PathBuf::from("~/Pictures/Screenshots"))
        );

        let cli = Cli::try_parse_from(["colorsnap", "--output-folder"]).unwrap();
        assert_eq!(
            cli.output_folder,
            Some(PathBuf::from("~/Pictures/Screenshots"))
        );

        let cli = Cli::try_parse_from(["colorsnap", "-o", "/tmp/shots"]).unwrap();
        assert_eq!(cli.output_folder, Some(PathBuf::from("/tmp/shots")));

        let cli = Cli::try_parse_from(["colorsnap", "-o", "-f", "shot.png"]).unwrap();
        assert_eq!(
            cli.output_folder,
            Some(PathBuf::from("~/Pictures/Screenshots"))
        );
        assert_eq!(cli.filename.as_deref(), Some("shot.png"));

        let cli = Cli::try_parse_from(["colorsnap"]).unwrap();
        assert_eq!(cli.blur, None);
        assert_eq!(blur_level_to_radius(cli.blur), 0);

        let cli = Cli::try_parse_from(["colorsnap", "--blur"]).unwrap();
        assert_eq!(cli.blur, Some(3));
        assert_eq!(blur_level_to_radius(cli.blur), 5);

        let cli = Cli::try_parse_from(["colorsnap", "--blur", "1"]).unwrap();
        assert_eq!(cli.blur, Some(1));
        assert_eq!(blur_level_to_radius(cli.blur), 1);

        let cli = Cli::try_parse_from(["colorsnap", "--blur", "2"]).unwrap();
        assert_eq!(cli.blur, Some(2));
        assert_eq!(blur_level_to_radius(cli.blur), 3);
    }
}
