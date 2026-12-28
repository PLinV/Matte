# UI and input

## Starting

```rust
let app = matte_app::start()?;     // first thing in main
let ui = MyWindow::new()?;         // then the Slint components
app.on_event(move |e| { ... });
ui.show()?;
app.run()?;                        // until Stop
```

`start()` connects to the shell and installs the Slint platform that
draws into the app's surface. It returns `Error::NotStarted` when the
program wasn't started by the shell (run it with `--headless`, see
[testing](testing.md)). `App` is cheap to clone and lives on the UI
thread.

`app.id()`, `app.data_dir()` and `app.preferences()` say who it is,
where to keep its files and what the viewer prefers.

## Events

`on_event` gets every `matte_app::Event`, on the UI thread:

| Event | When |
|---|---|
| `Open(Intent::Launch)` | Started from its tile: show the start screen. |
| `Open(intent)` | Started, or brought back, for another [intent](intents.md) it accepts. |
| `Action { action, repeat }` | A key for the app (below). |
| `Visible(bool)` | `false` while the player, the system keyboard or the screen saver covers it, or the box sleeps: stop what moves. |
| `Preferences(p)` | Reduce motion changed: set `Theme.reduce-motion`. |
| `PlaybackProgress(p)` | Where what `play` started is, while it plays ([player](api/player.md)). |
| `PlaybackEnded(r)` | What `play` started has stopped ([player](api/player.md)). |
| `TextEntered { id, text }` | The system keyboard closed. |
| `System(e)` | [System API](api/system.md) news. |
| `Stop` | The app is being stopped: save now. `run()` returns after it. |
| `ResolveChannel { id, channel }`, `RefreshLineup { id }` | Channel providers only ([Live TV](api/live-tv.md)). |

## Actions

The shell reads remotes, keyboards, controllers and HDMI-CEC and turns
keys into `Action`s with the keymaps in `policy/keymaps/`, so an app never
cares which device it was. Held keys repeat (`repeat: true`) at the design
system's 8 steps a second.

The app gets `Up`, `Down`, `Left`, `Right`, `Ok`, `Back`, `PlayPause`,
`Play`, `Pause`, `Stop`, `FastForward`, `Rewind`, `Info`, `Tracks`,
`ChannelUp`, `ChannelDown` and `Guide` (the last three don't repeat; the SDK
of an app built before them skips them).
The system keeps `Home` (pressed: back to Home, every app stopped; held:
Quick settings over the app), `Menu` (Quick settings), `VolumeUp`,
`VolumeDown`, `Mute` and `Power`.

Back is the app's: it goes back one screen, and on the first one the app
calls `app.close()`.

## Focus

The app keeps its own focus: which row, which tile. Keep it in Rust and
pass it to the UI as properties (`focused: root.focus == i`); the design
system's components draw focus as the rest of the system does (a white
fill for rows, a ring for tiles, animated with `Theme.focus-move`).
`matte_app::step(index, len, delta)` moves within a list without
wrapping, as everywhere on Matte.
`matte_app::update_model(&model, rows)` refreshes a `VecModel` with new
rows, touching only those that changed, so a list keeps its focus and
scroll when it is refreshed.

## The design system

`@matte/theme.slint`: `Theme` (colours, type, spacing, radii, motion) and
`Icons` (SVG path data for `Icon`). `@matte/components.slint`: `ListRow`,
`OptionRow`, `NavItem`, `AppTile`, `QuickTile`, `Switch`, `Icon`,
`IconButton`, `FocusRing`, `SectionHeader`, `Hint`, `DialogButton`,
`VolumeBar`. `@matte/types.slint`: the rows they show (`SettingRow`,
`ChoiceRow`, `NavEntry`, `DialogOption`). `@matte/choice.slint`:
`ChoiceScreen`, a setting's options with what each does.

`Entrance { key: <page title>; … }` (in `@matte/components.slint`) makes
a page's content arrive when it changes: from 24px to the right, fading
in, over `Theme.screen-in`; it only fades with Reduce motion.

`FocusList { active: <focus is in it>; … }` is a column of rows that
scrolls with the focus: it stays still while the focus moves inside it,
and scrolls only when the focused row comes near its top or bottom. Each
row calls `list.reveal(self.y, self.y + self.height)` when it takes the
focus or moves. `FocusScroll` is the same rule alone, for a grid or a list
that places its rows itself: it gives the `offset` to scroll by.

Shadows and gradients come from `Theme` too, never written out by hand:
an element that floats casts `Theme.shadow-N` (`-y`, `-blur`, and the
colour; 1 a focused key or button, 2 a focused card or a toast, 3 a panel
or dialog), and text over a picture sits on a scrim (`Theme.scrim-bottom`,
`Theme.scrim-left`, `Theme.scrim-full` behind a dialog). Nothing else is a
gradient: no tinted fills, no glows.
An 8-bit screen has only a few levels across a dark gradient or a
shadow's soft edge, which show as bands: where the GPU draws, the shell
lays a fine grain over the whole UI (one level up on every other dark
pixel), so an app's gradients and shadows don't band either.

Draw at 1920x1080 with `Theme.margin-x` and `Theme.margin-y` around the
edges (the TV's safe area). On a 4K screen the app draws at twice the
pixels: Slint does it, nothing to change.

## Text

The system keyboard asks the viewer for text, whatever they type it with
(the on-screen keys, a keyboard):

```rust
let id = app.text_input(TextRequest {
    title: "Wi-Fi password".into(),
    subtitle: "for Living Room".into(),
    secret: true,          // hidden, never logged
    min_len: 8,
    max_len: 63,
    done_label: "Join".into(),
    ..Default::default()
});
// later: Event::TextEntered { id, text: Some(password) }, or None if the viewer left
```

`initial` fills the field; `empty_hint` is shown under it while empty.
`layout: TextLayout::Address` gives the on-screen keys for a server's
address: `.`, `:`, `/` and `_` next to the letters, in place of the space
bar (`TextLayout::Text`, the default, has the space bar).
