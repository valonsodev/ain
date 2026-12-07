# ain

`ain` is a Wayland screen zoomer based on [boomer](https://github.com/tsoding/boomer). It freezes your current monitor in a fullscreen overlay so you can zoom, pan, spotlight the cursor, and draw on top. Compared to [woomer](https://github.com/coffeeispower/woomer), it sends the screen capture straight from Wayland to the GPU and only renders on input, so it starts fast and stays light.

## Install

You need a Wayland compositor that supports `wlr-screencopy` and `wlr-layer-shell` (sway, Hyprland, river, niri, or Wayfire), Rust 1.88+, and the development libraries for Wayland, EGL, and xkbcommon.

On Arch Linux, clone the repo and install with the included `PKGBUILD`:

```sh
git clone https://github.com/valonsodev/ain
cd ain/arch
makepkg -sic
```

Or install directly with Cargo:

```sh
cargo install --path .
```

## Flags

| Flag | Default | Description |
| --- | --- | --- |
| `--background <COLOR>`, `--bg` | `#1e1e1e` | Color around the screenshot (`#rrggbb` or `#rrggbbaa`; alpha below `ff` lets the live desktop show through) |
| `--line-color <COLOR>`, `--path-color` | `#f44336` | Color of drawn paths (`#rrggbb` or `#rrggbbaa`) |
| `--spotlight-radius <PX>` | `140` | Spotlight radius in logical pixels |
| `--spotlight-feather <PX>` | `90` | Soft edge width around the spotlight in logical pixels |
| `--spotlight-floor <0..1>` | `0.25` | Brightness outside the spotlight (`0` is black, `1` is no dimming) |
| `-h`, `--help` | | Print help |
| `-V`, `--version` | | Print version |

## Shortcuts

| Input | Action |
| --- | --- |
| Scroll | Zoom in or out around the cursor |
| Left-drag | Pan |
| Right-drag | Draw a path |
| `C` | Clear all paths |
| `Ctrl+Z` | Undo the last path |
| `Ctrl+Shift+Z` | Redo |
| Hold `Ctrl` | Spotlight around the cursor |
| `q`, `Esc`, `Ctrl+C` | Quit |
