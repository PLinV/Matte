# 0052: The player takes sound and subtitles from URLs of their own, and skips parts

**Decision.** An app's `Play` (`dev.mattetv.player.v1` and the system apps'
`PlayRequest`) can give, besides `url`:

- `audio`: sound tracks, each at a URL of its own, with a language, a
  name and which plays first. `url` is then the video alone: any sound in
  it isn't played.
- `subtitles`: text subtitles (WebVTT, SRT, ASS), each at a URL of its
  own, offered with the title's.
- `skip`: parts of the title, from `start_ms` to `end_ms`, that the
  player passes over by itself, with a label it shows when it does
  ("Sponsor skipped").

The shell gives the playback a custom input (`PlayerInput::Custom`,
decision 0027): the video, each sound and each subtitle a source, all sent
the call's headers. Without `audio` and `subtitles` nothing changes: `url`
is a container, as before. With subtitles alone, the video and its own
sound share one demuxer. They read and seek the film once.

**Why.** Streaming services keep the video and each language's sound
apart (adaptive streaming), and captions in files of their own. YouTube
sends a single stream with sound only up to 360p; everything sharper is
video alone, its sound elsewhere. The playback already opens a title from
several sources and keeps them in sync (a custom input, decision 0027);
only the apps' API couldn't say so. The other way, the app joining them
into one stream on a local server, puts every byte through the app twice,
makes each seek a round trip through it, and leaves the player's reading
ahead and reconnecting (decision 0024) to each app to redo.

Skipping is the player's because only the player knows, at once, where
playback is. An app hears the position every 10 s (`PlaybackProgress`):
too late to leave a part, and a seek API would have the app racing the
viewer's own keys. A list given up front is checked against each position
the playback reports (4 a second).

**How skipping goes.** A part is passed over when playback goes from
before its start into it, by playing: heard less than 3 s into it, and more
than 1 s from its end. Opening at its very start (a part at 0) counts. A
seek into a part, or a title resumed in the middle of one, plays it: the
viewer chose to be there, and Back to the part is how they watch what was
skipped. Not while live TV plays, nor while the viewer moves the playhead.

**Bounds.** 32 sound tracks, 128 subtitles, 256 parts; every URL http or
https, as `url`. A language that isn't a code ("en", "pt-BR") is dropped.
A part that ends where it starts, or before, is dropped.

**Older systems.** The three fields are newer than `dev.mattetv.player.v1`.
`Play`'s parameters are read strictly: a system without them answers
`InvalidParameter` naming the field. An app calls again without them and
plays what it can (YouTube's 360p stream, no skipping); the interface
stays v1, since a call without them is the same as before.

**Not yet.** DASH and HLS manifests (the app lists the sources itself);
telling the app what was skipped; the viewer turning skipping off in the
player (apps have their own setting).
