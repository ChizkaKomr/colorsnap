# colorsnap

<img width="1920" height="1080" alt="image" src="https://github.com/user-attachments/assets/03188291-1b75-4fe9-bb6c-c62d7702ff1e" />
<img width="1920" height="1080" alt="image" src="https://github.com/user-attachments/assets/29975524-5498-44bc-b92e-0093b35ef108" />



A fast, pure-Rust Wayland screenshot tool for Hyprland and wlroots compositors—no `slurp`, `grim`, or `wl-copy` required.

When invoked, `colorsnap` immediately freezes the screen in black and white, reveals your mouse selection in original full color with a rounded colored border, disappears on release, and copies the cropped PNG to your Wayland clipboard.

## Requirements

- A Wayland compositor supporting:
  - `zwlr_screencopy_manager_v1`
  - `zwlr_layer_shell_v1`
- Rust toolchain (`cargo`) to build from source.

## Installation

Run the installation script:

```bash
./install.sh
```

Or install directly with Cargo:

```bash
cargo install --path .
```

Make sure `~/.cargo/bin` is in your `PATH`.

## Usage

```text
colorsnap [OPTIONS]
```

- `colorsnap` — freeze screen, drag to select a region, and copy PNG to clipboard.
- `-o, --output-folder [<OUTPUT_FOLDER>]` — also save the PNG to disk (defaults to `~/Pictures/Screenshots` if no path is given).
- `-f, --filename <FILENAME>` — custom filename when saving with `-o`.
- `-r, --raw` — write raw PNG bytes to `stdout` instead of copying to the clipboard.
- `-b, --blur [<BLUR>]` — blur the frozen black-and-white background (`1` = light, `2` = medium, `3` = default when no value is given).
- `-h, --help` — print help.
- `-V, --version` — print version.

Press `Esc` or right-click to cancel.

### Hyprland Keybind Example

```ini
hl.bind(mainMod .. " + SHIFT + S", hl.dsp.exec_cmd("colorsnap"))
```

## Custom Border Color & Matugen

`colorsnap` reads `~/.config/colorsnap/colors.conf` (or `$XDG_CONFIG_HOME/colorsnap/colors.conf`) if present:

```conf
border = #cba6f7
```

Supported formats: `#RRGGBB`, `#RRGGBBAA`, `0xRRGGBB`, `0xRRGGBBAA`.

A Matugen template is included at `matugen/colorsnap-colors.conf`:

```toml
[templates.colorsnap]
input_path = '~/.config/matugen/templates/colorsnap-colors.conf'
output_path = '~/.config/colorsnap/colors.conf'
```
