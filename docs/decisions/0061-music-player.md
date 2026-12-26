# 0061: The music player

**Decision.** Music has a player of its own in the system: a queue the
shell keeps, played by the one player service (decision 0003), on the
player's screen or behind any other. It plays music files from USB drives
(Files), audio CDs (CD/DVD/Blu-ray) and whatever apps give it
([Music](../apps/api/music.md)). There is no music app.

## The queue is the shell's

- An app asks with `PlayMusic`: pieces in order, and which one first. The
  shell keeps them (`app/music.rs`) and opens each in turn. So the music
  goes on when the viewer leaves the player's screen (Back, Home) and when
  the app is stopped, without apps running in the background (decision
  0022 stands).
- It ends when the queue does, with the Stop key, or when anything else
  plays: one player, and nothing comes back on its own afterwards.

| What happens | The music |
|---|---|
| A video, a channel or an app's own sound (0041) plays | ends |
| Live TV's muted preview (0034) | goes on; there is no preview meanwhile |
| Power > Sleep | pauses, as a video |
| The screen saver | goes on, its title on it; the box doesn't sleep meanwhile (0069) |
| Its drive or disc is taken out | ends |

- A piece that can't be played is skipped, and said. After three in a row
  (a drive that went) the music stops.
- Behind another screen, the remote's Play, Pause, Stop, Next and Previous
  keys are the music's. Home says what plays at the left of its top bar
  (cover, title; Left from the clock, OK opens its screen). Quick settings
  have a card for it over the tiles, as phones show music in their
  notifications: the cover blurred behind, the cover and the title, then
  the time on, the bar and the time it lasts beside play or pause and
  next; OK on the card opens its screen. `Action::Next` and `Previous`
  are never sent to apps: one built before them couldn't read the message.

## The screen

The video player's (decision 0026), so there is one to learn: badges, title
and buttons at the bottom, the same panels and keys. The cover is in the
middle, over the cover blurred. What differs:

- The controls stay up, and Back leaves the screen.
- The buttons are Previous, Next, Shuffle, Repeat (all, then one), About,
  Queue, Lyrics (when there are some), Audio (only with several tracks) and
  Info. The first four act at
  once. Previous starts the piece over once it has played 3 s.
- About is every tag the file has: the usual ones, then the others under
  the file's own names.
- The Lyrics button (the remote's Subtitle key too) puts the lyrics in place
  of the cover, large, over the cover blurred; the cover is small beside the
  title. They stay on from piece to piece. With times (LRC, in the file's
  lyrics tag) they follow the music: the line sung is bright. Up from the
  buttons goes into them, OK plays from a line; left alone for 5 s they
  follow again. Without times, Up and Down scroll them.
- Info leaves out the picture and the display.
- A file without pictures that an app gives to `play` looks the same, but
  keeps `play`'s promise: it stops when it is left.

## Tags and covers

Read by the player service, never by the shell: a broken file can't take
the launcher down. FFmpeg gives the tags (ID3, Vorbis comments, MP4; Ogg
and Opus keep theirs on the stream) and the picture.
`matte_media::tags` makes one set of fields of them and keeps the rest. The
cover is copied into the run folder while the title is open; without one,
`cover`, `folder` or `front` in the file's folder is used. The shell only
decodes that picture, as it does posters. The queue's other pieces are read
one at a time (`PlayerCommand::Probe`) so that its list has names.

ReplayGain is shown, not applied.

## Names in any script

Music made it plain that Inter and Space Grotesk have no Korean, Japanese
or Chinese: names and lyrics were blank. The image now has Noto Sans CJK
(one weight, 16 MB, 14 MB more in the image), which the shell and the apps
built on `matte-app` fall back to (`matte_app::fonts`), for Cyrillic, Greek
and signs (♪) that Space Grotesk lacks too. It is mapped from its file, not
built into each program. It has one shape for each Chinese character, the
simplified Chinese one: some Japanese and traditional ones look a little
foreign. Arabic has Noto Sans Arabic (one weight, 140 KB), loaded the same
way; its letters join and run right to left within a line, the screens stay
left to right. Hebrew, Thai and Indic scripts still have no font, nor do
text subtitles get these.

## No gap between pieces

The shell says what follows (`Preload`). The player opens it 15 s before
the end, and goes on decoding with it into the same sound queue when the
output gets the same format. `PlayerEvent::Next` comes when it is *heard*,
not when it is decoded (up to 2 s earlier). Until then the title before is
kept, so that a seek still goes there. Another rate or sample size means
opening the device again: a short gap, as before.

## Audio CDs

- **devd** asks the drive for the disc's kind before it looks for a
  filesystem, which an audio CD doesn't have. It is a volume with the state
  `AudioCd`, not mounted. Its tracks tell it from another disc.
- **Reading** (`matte-cdda`) is through the kernel's CD-ROM driver, without
  a library: the table of tracks, CD-Text, and sectors of sound. The player
  opens `cdda:///dev/sr0?track=3` and gets the track as a WAV file. A
  sector that can't be read after a few tries is silent. Only `/dev/srN` is
  accepted. It is a crate apart from `matte-disc` so that devd doesn't link
  libdvdread and libbluray.
- **Eject** while it plays: devd says so first (`DevEvent::Ejecting`), the
  shell stops the music, and devd tries for 2 s.
- A CD with data too plays as an audio CD; its files aren't shown.

## What a file or a CD doesn't say

A CD's own CD-Text and a file's own tags come first. What is missing can be
looked up, **only if the viewer turns it on**, in Settings > General > Privacy:

| Setting (off by default) | Asks | Sends |
|---|---|---|
| Look up music info online | MusicBrainz for names, the Cover Art Archive for covers | the CD's identifier (a hash of its tracks' places); or a piece's title, artist, album and length, or its ISRC |
| Look up lyrics online | LRCLIB | title, artist, album and length |

- `matte-lookup` does it, through one function that reads the setting just
  before each request: turned off in the middle, the next one isn't made.
  The player service runs it for pieces (the shell asks, `LookUp`), the
  CD/DVD/Blu-ray app for discs.
- A piece is looked up as it plays, if its title, artist, album, cover or
  lyrics are missing. Again when it is resumed, and as soon as a setting is
  turned on, for the piece on. Names, cover and lyrics show as each comes. Its file's name is used when it has no tags ("Artist -
  Title"). Without both a title and an artist nothing is asked: the answer
  would be another piece.
- An answer counts if its title, artist and length are the piece's. Of the
  albums it is on: the file's, else an official album, the first that came
  out. It only fills in what is missing, and is never written to the file.
- The User-Agent names Matte. Nothing is said of the box or the viewer.
- Answers are kept (200 discs, 2000 pieces) and used without asking again,
  the settings off too. What isn't found is asked again after a week. At
  most one request a second, as MusicBrainz asks.

## For apps

`play_music` for system and older apps, `dev.mattetv.music.v1` for sandboxed
ones (`min_api` names `music`), with decision 0040's rules: http and https
only, covers copied when the call comes, bounds on everything.

## Not now

A library of a drive's albums and artists, playlist files, recognising a
piece by its sound, CD ripping, error correction beyond what the drive does,
and the queue after a restart.
