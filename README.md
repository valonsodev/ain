# ain

ain freezes your screen and lets you zoom, pan, draw on it and spotlight
part of it. It is meant for presentations, screen sharing and pointing at
small things on a high-resolution display.

When you launch it, ain grabs the current output with `wlr-screencopy`
(the mouse cursor is left out), covers the screen with a fullscreen overlay
and renders the capture on the GPU through EGL / OpenGL ES 3. Zooming and
panning stay smooth at any level because only the view changes; the
screenshot is uploaded once. Nothing is written to disk: when you quit,
the overlay and the screenshot are gone.

## Requirements

- A Wayland compositor that implements both
  - `zwlr_screencopy_manager_v1` (any version), and
  - `zwlr_layer_shell_v1`.

  That covers wlroots-based compositors such as sway, river and Wayfire, and
  others that implement the wlr protocols, such as Hyprland and niri.
  GNOME and KDE Plasma do not provide `wlr-screencopy`, so ain does not work
  there.
- A GPU and driver with EGL and OpenGL ES 3.0 support (Mesa or a vendor
  driver).
- At runtime: `libwayland-client`, `libwayland-egl`, `libEGL` and
  `libxkbcommon`.

## Building and installing

You need a Rust toolchain (1.88 or newer), `pkg-config`, and the development
packages for Wayland, EGL and xkbcommon:

| Distribution  | Packages                                             |
| ------------- | ---------------------------------------------------- |
| Arch Linux    | `wayland libglvnd libxkbcommon pkgconf`              |
| Debian/Ubuntu | `libwayland-dev libegl-dev libxkbcommon-dev pkg-config` |
| Fedora        | `wayland-devel libglvnd-devel libxkbcommon-devel pkgconf-pkg-config` |

Then, from a checkout of this repository:

```sh
cargo install --path .
```

This builds an optimized binary and puts it in `~/.cargo/bin/ain`. To build
without installing, run `cargo build --release`; the binary ends up in
`target/release/ain`.

## Usage

```sh
ain [OPTIONS]
```

ain captures the output that the compositor places the overlay on (usually
the focused one), fits the screenshot to the screen and waits for input.

| Option                       | Default   | Description                                                         |
| ---------------------------- | --------- | ------------------------------------------------------------------- |
| `--background <COLOR>`       | `#1e1e1e` | Color shown around the screenshot when you zoom out or pan past it. Alias: `--bg`. |
| `--line-color <COLOR>`       | `#f44336` | Color of drawn paths. Alias: `--path-color`.                        |
| `--spotlight-radius <PX>`    | `140`     | Radius of the spotlight, in logical pixels.                         |
| `--spotlight-feather <PX>`   | `90`      | Width of the soft edge around the spotlight, in logical pixels.     |
| `--spotlight-floor <0..1>`   | `0.25`    | Brightness outside the spotlight: `0` is black, `1` is no dimming.  |
| `-h`, `--help`               |           | Print help, including the controls.                                 |
| `-V`, `--version`            |           | Print the version.                                                  |

Colors are written as `#rrggbb` or `#rrggbbaa`. A translucent `--background`
lets the live desktop show through around the screenshot (`#00000000` makes
it fully transparent); a translucent `--line-color` draws see-through paths.
For example:

```sh
ain --line-color '#00e5ff' --spotlight-radius 200 --spotlight-floor 0.4
```

## Controls

| Input             | Action                          |
| ----------------- | ------------------------------- |
| Scroll            | Zoom in or out around the cursor |
| Left-drag         | Pan                             |
| Right-drag        | Draw a path                     |
| `C`               | Clear all paths                 |
| `Ctrl+Z`          | Undo the last path              |
| `Ctrl+Shift+Z`    | Redo                            |
| Hold `Ctrl`       | Spotlight around the cursor     |
| `q`, `Esc`, `Ctrl+C` | Quit                         |

## Binding it to a key

ain is most useful on a hotkey. Some examples, using Super+Z:

**sway** (`~/.config/sway/config`):

```
bindsym $mod+z exec ain
```

**Hyprland** (`~/.config/hypr/hyprland.conf`):

```
bind = SUPER, Z, exec, ain
```

**river** (`~/.config/river/init`):

```sh
riverctl map normal Super Z spawn ain
```

**niri** (`~/.config/niri/config.kdl`, inside the `binds` block):

```kdl
Mod+Z { spawn "ain"; }
```

If you installed with `cargo install`, make sure `~/.cargo/bin` is on the
`PATH` your compositor sees, or use the full path to the binary.

## License

ain is licensed under either of

- Apache License, Version 2.0 ([LICENSE-APACHE](LICENSE-APACHE) or
  <https://www.apache.org/licenses/LICENSE-2.0>)
- MIT license ([LICENSE-MIT](LICENSE-MIT) or
  <https://opensource.org/licenses/MIT>)

at your option.

Unless you explicitly state otherwise, any contribution intentionally
submitted for inclusion in the work by you, as defined in the Apache-2.0
license, shall be dual licensed as above, without any additional terms or
conditions.
