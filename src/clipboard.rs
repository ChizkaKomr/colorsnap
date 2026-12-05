use anyhow::{Context, Result};
use std::io::{Read, Write};
use std::process::{Command, Stdio};
use wl_clipboard_rs::copy::{MimeType, Options, ServeRequests, Source};

/// Spawn a detached background instance of this binary (`--internal-serve-clipboard`)
/// so the Wayland clipboard remains valid after the main process exits immediately.
pub fn copy_png_to_clipboard(png_bytes: &[u8]) -> Result<()> {
    let exe = std::env::current_exe().context("Failed to locate current executable")?;
    let mut child = Command::new(exe)
        .arg("--internal-serve-clipboard")
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .context("Failed to spawn clipboard server process")?;

    if let Some(mut stdin) = child.stdin.take() {
        stdin
            .write_all(png_bytes)
            .context("Failed to write PNG bytes to clipboard server")?;
    }

    // Intentionally do not wait on `child`: it serves Wayland clipboard requests
    // until another application takes clipboard ownership, then exits on its own.
    Ok(())
}

/// Entry point for `--internal-serve-clipboard`: reads PNG bytes from stdin and serves
/// them as `image/png` on the Wayland clipboard until ownership is lost.
pub fn serve_clipboard_from_stdin() -> Result<()> {
    let mut png_bytes = Vec::new();
    std::io::stdin()
        .read_to_end(&mut png_bytes)
        .context("Failed to read PNG bytes from stdin")?;

    if png_bytes.is_empty() {
        return Ok(());
    }

    let mut opts = Options::new();
    opts.serve_requests(ServeRequests::Unlimited);
    opts.foreground(true);
    opts.copy(
        Source::Bytes(png_bytes.into_boxed_slice()),
        MimeType::Specific("image/png".to_string()),
    )
    .context("Failed to serve PNG to Wayland clipboard")?;

    Ok(())
}
