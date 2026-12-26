# Plan: translating Matte

Status: done, French and German shipped. The decisions are in
[ADR 0066](decisions/0066-languages.md); this page keeps the steps, and
says where the work differed from the plan.

## Where things stand

- Every label is English, and most of it is built in Rust, not Slint:
  the `.slint` files hold about 30 `text: "..."` literals, while Settings'
  rows (`src/apps/settings/src/rows/*.rs`, `choice.rs`, `vpn.rs`,
  `diagnostics.rs`), the shell (`src/bin/shell/src/app/*.rs`), the Store,
  `matte-settings`' `labels.rs` and `errors.rs` (ADR 0062) and some
  daemons (netd's Wi-Fi/VPN replies, btd's pairing advice) produce the
  strings the viewer reads.
- Fonts already cover Latin, Cyrillic, Greek, CJK and Arabic (Inter, Space
  Grotesk, Noto Sans CJK and Noto Sans Arabic fallbacks in
  `src/lib/app/src/fonts.rs`). Arabic is for names (songs, files): no
  screen is mirrored.
- Keyboard layouts exist (`keyboard_layout` in settings.toml, `TextMap` in
  `matte-input`), separate from any notion of language.
- Slint is pinned at 1.19.1, which has `@tr()` with plurals and contexts
  and *bundled* translations: `.po` files compiled into the binary by
  `slint-build` (`with_bundled_translations`), chosen at runtime with
  `slint::select_bundled_translation`. No libintl or gettext at runtime.
- Sandboxed apps can't read settings.toml; the SDK tells them nothing
  about the viewer's language.

## Decisions to take

1. **One catalogue format: gettext `.po`, compiled in.** Slint already
   reads it; translators and tools (Weblate, Poedit) know it. Nothing is
   loaded from disk at runtime, so a missing file can't leave a box
   half-translated, and the base image gains no runtime dependency.
2. **One catalogue per language for the whole system**: `po/<lang>.po`,
   from one template, `po/matte.pot`. Slint reads
   `<dir>/<lang>/LC_MESSAGES/<crate name>.po` and bundles only the
   strings the crate's `.slint` files use, so `matte-app-build` copies
   each catalogue there under the crate's name: the `@matte` components'
   strings come along, with no domain to keep apart. `matte-i18n` builds
   the same files in for Rust text. No default context (Slint's
   `DefaultTranslationContext::None`): the same English text is one
   entry, from Slint or from Rust; a context is given only where one word
   means two things.
3. **Languages are BCP 47 tags** (`en`, `fr`, `de`, `pt-BR`). Fallback:
   `pt-BR` → `pt` → `en`. English is the source text, not a translation.
4. **Language is a system setting**, `language = "fr"` in settings.toml,
   `None` meaning English. It is not tied to the keyboard layout, but
   choosing a language proposes the matching layout.
5. **Changing language applies without a reboot**: programs watch the
   setting (how, `matte-watch` or a message from Settings, is settled in
   step 2; `show_error_details` is only polled once a second) and re-select;
   Rust-built models are rebuilt (see step 3).
6. **First pass: left-to-right scripts only.** Arabic and Hebrew need
   mirrored layouts and a font; they are a later step, listed below.

## Steps

Each step is one or more commits that build and pass `just test` on their
own.

### 1. `matte-i18n` crate (`src/lib/i18n`)

- `tr!("Text")`, `tr!("ctx" => "Text {}", arg)`,
  `trn!("{n} app" | "{n} apps" % count)`: the same syntax and
  placeholders as Slint's `@tr`, so one extractor and one `.po` cover
  both.
- Its `build.rs` parses `po/*.po` (with `rspolib`, Slint's parser) into
  sorted tables, searched by (context, text). The plural rule is each
  file's `Plural-Forms` expression, parsed once at run time by a small
  evaluator.
- `matte_i18n::set_language(tag)`: picks the table with fallback, and
  calls `slint::select_bundled_translation` so Slint and Rust always agree.
  `language()` returns the active tag.
- Locale-aware formatting kept small and explicit: decimal separator
  (`44,1 kHz`), 12/24-hour clock. A table in the crate for the shipped
  languages, not ICU, which is far too large for the image. Month and
  weekday names are ordinary translated strings.
- Collation: Unicode-ordered, case- and accent-folded comparison for app
  and file lists (`matte_i18n::sort_key`). Not full UCA.
- Tests: fallback chain, plurals for `en`, `fr` (0 is singular), `pl`
  (three forms), missing-string fallback to English.

### 2. Wire it into the build

- `matte-app-build::config()` adds `with_bundled_translations` for the
  crate's domain, so the shell and every first-party app get it with no
  change to their `build.rs`. Third-party apps built with
  `matte-app-build` get it too, from their own `po/`.
- `matte-settings` gains `language: Option<String>` and a
  `language_changed` watch next to the existing settings reads.
- Each program calls `matte_i18n::set_language` at start and on change.

### 3. Mark the strings

Mechanical and large; one commit per program, so each is reviewable.

- `.slint`: `text: "Done"` → `text: @tr("Done")`.
- Rust: string literals the viewer reads → `tr!`. Names that aren't
  words stay as they are (HDMI, Dolby TrueHD, DTS-HD MA, codec names).
  Sentences are never glued from pieces: `format!("Couldn't install {}",
  name)` becomes `tr!("Couldn't install {}. Try again later.", name)`.
  ADR 0062's helpers keep their shape; the `what` they take is already a
  translated sentence.
- Models built from Rust (Settings rows, Home rows, Quick settings) are
  rebuilt on `language_changed`.
- Settings search (`search.rs`) matches the translated titles, accents
  ignored ("ecran" finds "Écran"). Matching the English titles as well
  was left out: it would build every page twice.
- Order: `@matte` components and `matte-settings` labels/errors → Settings
  (which holds the most text and setup) → shell → Store, Files, Discs,
  IPTV.

### 4. Daemons' messages

A daemon that words a message for the viewer (netd's Wi-Fi, VPN and
clock replies, btd's pairing advice, devd's eject messages, cecd, the
player's) words it in the box's language: it calls
`matte_settings::follow_language()` at start, which keeps `tr!` on the
language settings.toml names. A box has one language, so this gives the
viewer the same text as codes worded by the UI would, without changing
any protocol. The technical reason behind ADR 0062's switch (appd's and
the store library's, an iwd or BlueZ error) stays untranslated: it is for
developers, and so is the log.

### 5. Extraction and the translation workflow

- `tools/i18n.py extract` (`just i18n`) reads `tr!`/`trn!`/`tr_noop!` in
  Rust and `@tr` in Slint into `po/matte.pot`, and merges it into every
  `po/<lang>.po`: no gettext tools or Slint CLI needed, one line per
  string so diffs read well. `new`, `stats` and `untranslated` help
  translators.
- `just test` runs `tools/i18n.py check`, which fails when the template or
  a catalogue is out of date with the code (a string added without
  re-extracting), as the EDID check does.
- A pseudo-language `en-XA` (accented and 35 % longer: "[Ŝéţţîñĝš ···]")
  generated by the tool, available in development builds only, to find
  unmarked strings and labels that are cut.
- `just screenshots fr` (MATTE_LANGUAGE) renders in a language, and CI renders `en-XA` and the
  longest real language, so a cut label shows in review.

### 6. Setup and Settings

- Setup gets a first step, Language, before Welcome: a list of languages,
  each written in itself ("Deutsch", "Français", "日本語"), focus on the
  English. (Focus on the TV's menu language, from CEC's Get Menu
  Language, is left for later: cecd doesn't ask for it yet.) Moving the focus
  previews the language; OK keeps it. `SETUP_VERSION` is not raised: boxes
  already set up stay in English until someone changes it.
- Settings > General > Language & region: the same list, and a row "Also change the
  keyboard layout?" when the chosen language has a different default
  layout.
- The on-screen keyboard (`src/ui/keyboard.slint`) follows the keyboard
  layout, as now; its labels ("Space", "Done") are translated.

### 7. Sandboxed apps and the App Store

- The SDK exposes the language: `dev.mattetv.ui.v1` gains
  `GetLanguage() -> (language: string)` and a `LanguageChanged` signal
  (`api/dev.mattetv.ui.v1.varlink`, `src/lib/sdk`), and the app's
  container gets `LANG`/`LANGUAGE` at start for apps that use libc or
  gettext themselves.
- Manifests may translate their name and description: `name.fr = "..."`
  in `app.toml` and the OCI manifest (`docs/apps/manifest.md`,
  `oci-manifest.schema.json`); the repository TOML the same for the
  Store's listing. Missing ones fall back to the default.
- `docs/apps/` gains a page on translating an app with
  `matte-app-build` and `tr!`.

### 8. Shipped languages

Start with the languages whose speakers can review them: English plus
two or three (French and German are natural first ones, given the
keyboard layouts already tested). A language ships when it is complete
for Settings, setup and the shell; an app's missing strings fall back to
English without blocking a release. Image size: compiled tables are a few
tens of KB per language per program, measured in step 2's commit.

## Later, not in this plan

- The TV's menu language as setup's default (CEC Get Menu Language).
- Time zone and country names, which come from tzdata in English.

- Right-to-left (Arabic, Hebrew): Slint layout mirroring, a Noto Hebrew
  fallback in `fonts.rs` (Arabic has one), bidi text in the player's subtitles.
- Preferred audio and subtitle languages derived from the UI language
  (ADR 0062-starting-tracks lets apps choose; a default could follow the
  system language).
- Indic and Thai scripts (fonts, line breaking).
- Live TV guide data in the viewer's language when the source offers
  several.

## Risks

- **Strings built in Rust are the bulk of the work.** Step 3 is where the
  time goes; the pseudo-language is what keeps it honest.
- **Slint selects a bundled language only once a component exists**
  (`select_bundled_translation` fails before): programs select it after
  creating their window, and again on each change.
- **Text length.** German and French run 30 % longer than English; rows,
  buttons and the top bar must elide or wrap, which the `en-XA`
  screenshots catch.
- **Daemon replies change shape** (step 4): keep the English text in the
  reply until every client reads the code.
