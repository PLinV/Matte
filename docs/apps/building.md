# Building a system app

For an app that is part of the image, in `src/apps/`. Any other app is
sandboxed: start from the [quickstart](sdk-quickstart.md).

## The crate

`src/apps/<app>`, a member of the workspace, package and program
`matte-<app>`:

```toml
[dependencies]
matte-app.workspace = true
slint.workspace = true

[build-dependencies]
matte-app-build.workspace = true
```

`matte-app` brings Slint's software renderer and the platform that draws
for the shell; the app adds nothing else to show its UI.

## build.rs

```rust
fn main() {
    matte_app_build::compile("ui/main.slint");
}
```

It compiles the `.slint` files with the design system importable as
`@matte` (the Inter and Space Grotesk fonts come with it, built into the
program; what they lack, Korean, Japanese, Chinese and Arabic among others,
comes from the box's Noto Sans CJK and Noto Sans Arabic, which
`matte_app::start` loads):

```slint
import { Theme, Icons } from "@matte/theme.slint";
import { SettingRow, NavEntry, ChoiceRow } from "@matte/types.slint";
import { ListRow, NavItem, OptionRow, AppTile, FocusRing, Switch } from "@matte/components.slint";
import { ChoiceScreen } from "@matte/choice.slint";
```

## main.rs

```rust
slint::include_modules!();

fn main() {
    // First, before any Slint component: connects to the shell.
    let app = matte_app::start().expect("started by the Matte shell");
    let ui = HelloWindow::new().unwrap();
    let handle = app.clone();
    app.on_event(move |event| match event {
        matte_app::Event::Action { action: matte_app::Action::Back, .. } => handle.close(),
        _ => {}
    });
    ui.show().unwrap();
    app.run().unwrap();
}
```

The window inherits `Window`, 1920x1080, with `Theme.ground` as its
background.

## Adding it to the system

- `src/apps/<app>/app.toml`, its [manifest](manifest.md), with `banner.png`
  and `icon.png` beside it (`tools/app-art.py` draws them).
- `external/package/matte/matte.mk`: its name in `MATTE_BINS` (the program,
  in `/usr/bin`) and `MATTE_APPS` (the manifest and pictures, in
  `/usr/share/matte/apps/<app>`).
- `policy/apps.toml`'s `order`: its place on Home, if it accepts `launch`.

On a PC, `just run-desktop` runs the apps of the source tree
(`MATTE_APPS_DIR`, in place of `policy/apps.toml`'s `dir`).
