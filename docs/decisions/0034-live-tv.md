# 0034: Live TV

**Decision.** Live TV is the Live tab of the Home screen, the shell's own
(`src/bin/shell/src/app/live_tab.rs`, `src/ui/live.slint`). It doesn't
know where channels come from: *channel providers* do. Any app can be
one, the system's or an installed one, by declaring it in its manifest
(`provides = ["live-tv"]`). A provider publishes its channels and their
guide to the shell, which keeps them, shows them all in the Live tab and
plays them. The system's first provider is
IPTV (`matte.iptv`, `src/apps/iptv`), which reads M3U playlists and their
XMLTV guide. The API is documented in [docs/apps/live-tv.md](../apps/live-tv.md).

Live TV was built in phases: channel providers, the app and MPEG-TS
streams first, then HLS, then the preview of the focused channel, then
pausing live TV. It was a system app (`matte.tv`) until it became a tab
of Home, beside Home's own tab and Apps ("Why", below). The last phase is
DVB tuners (an Antenna app, another provider).

## Providers publish; the shell keeps

- **Apps don't run in the background** (decision 0022), but a guide must
  show channels whose app isn't open. So providers publish, as apps
  publish Home's rows: `PublishLineup` (every channel, in place of the
  last lineup) and `PublishGuide` (one channel's programmes). The shell
  keeps them in `<data>/live` (`matte-live`, `src/lib/live`): a lineup per
  provider, and a file per channel's guide, written whole and renamed
  into place.
- **One writer.** Only the shell writes there. The Live tab reads the
  files for the rows on screen only, again when what is kept changes. A
  system app can read them too; a revision in the system news
  (`SystemEvent::LiveTv`) tells it when they changed. Sending 7 days of
  guide over the app socket for every change would be megabytes.
- **What is kept.** A provider's channels are refused whole when they are
  wrong: an id twice, a picture given by a relative path, a stream that
  isn't http(s). The guide keeps the programmes that haven't ended and
  start within 7 days. Overlaps are cut where the next programme starts,
  so a provider's messy guide still draws a clean grid. The limits are
  3,000 channels a provider and 2,000 programmes a channel. A provider no
  longer installed loses what it published.
- **The viewer's channels.** Favourites and the channels watched last are
  in `viewer.json`, also written by the shell: OK on a channel in the
  guide (or a system app's `SetFavourite`), and each channel tuned to.

## A run without a screen

Some channels can't be published with their address: a token that
expires, an address the service hands out at the last moment. Their
source is `Resolve`: when the channel is tuned to, the shell asks the
provider (`ResolveChannel`), and plays what it answers.

If the provider isn't running, the shell starts it *without a screen*: the
same process, socket and surface as any run, but nothing is shown, and it
gets `ResolveChannel` instead of `Open`. Once it has answered (10 s at
most) it is stopped as usual. The same goes for `RefreshLineup`: when the
Live tab shows (or a system app asks, `SystemRequest::RefreshLive`), every
provider whose lineup is
12 h old or more is asked to publish again, one after the other, 60 s at
most each. A run without a screen may only publish and answer. Anything
else it asks is ignored. If the viewer opens the app meanwhile, that run
comes on screen rather than a second one starting.

This bends decision 0022's rule that nothing runs in the background. It
does so only while the shell waits for an answer, and only because the
viewer did something: tuned to a channel, or went to the Live tab.

## Watching

- **The shell plays.** From the Live tab, or a system app's
  `SystemRequest::Watch { channel, zap }`, the shell plays the channel
  with the system's player, the same screen as everything else (decision
  0026). Zapping, the banner and the channel list are the player's: an
  app under the player couldn't draw over it, and the tab needs nothing
  else.
- **Keys.** Channel +/− zap through `zap` (the list the viewer
  tuned from: All channels, Favourites, a provider, a kind), round the
  list. OK and Guide open the channel list over the picture. Left, Right
  and Info bring the banner. Up and Menu go to the buttons, as in any
  title (About is the programme, then Subtitles, Audio and Info), Down
  brings the banner, and Back stops. Play/Pause, Left and Right pause and
  move in what is kept ("Pausing live TV", below): Up and Down don't zap, a key pressed
  to reach the buttons mustn't change the channel. Channel
  +/− are `channel-up`/`channel-down` (remotes' `KEY_CHANNELUP`,
  `KEY_CHANNELDOWN`, CEC 0x30/0x31, Page Up/Down on a keyboard), and Guide
  is `guide` (`KEY_EPG`, `KEY_PROGRAM`, CEC 0x53, G). They don't repeat
  when held: that would open eight streams a second.
- **The banner** is the player's controls: the channel (logo, number,
  name, LIVE), the programme and its episode, its time line from start to
  end filled up to now, the time left, and what is next. It shows when
  tuning, when the picture comes, and on a key.
- **A channel that can't play** stays on screen with why, so the viewer
  zaps on rather than being dropped back in the guide.
- When it stops, the Live tab's guide is on the channel watched last. A
  system app that asked hears `PlaybackEnded` with the channel's `tv://`
  URI.

## Live streams

- **MPEG-TS over HTTP(S)**, endless. `PlayerInput::Container { live: true }` opens it with
  `Stream::open_live`. It sends no range requests, and a connection that
  drops is opened again on the stream as it is then: what aired meanwhile
  is missed, and the demuxer picks up at the next packet. What it sends
  goes into the time-shift buffer ("Pausing live TV"), and seeking moves
  within that only.
- **Two seconds of pre-roll.** A server sends at the stream's own pace, so
  frames decoded as they come would always be late. They would be skipped
  by the rule that keeps a slow decoder from starving the sound. The
  stream buffers for 2 s before FFmpeg opens it, and the clock keeps that
  lead.
- **The first picture.** A channel is joined between two keyframes. The
  playback starts the clock at the first decodable picture and drops the
  sound before it, rather than play sound over black until the next
  keyframe.
- **No seek on a track change**: a live stream has nothing to go back to.
  The new audio track follows from what is decoded next.

## HLS

Most IPTV channels are HLS: their address answers a playlist of short
segments, not the stream. `matte_http::hls` reads it; FFmpeg still gets one
stream of bytes and no network (decision 0024), so a playlist can't make
it open files or other hosts.

- **Which addresses.** One whose path ends in `.m3u8`, or a live address
  whose answer starts with `#EXTM3U`, whatever its type: servers send
  playlists as `text/plain` or without an extension, which FFmpeg's own
  detection refuses.
- **The variant.** From a master playlist, the best by bandwidth up to
  2160 lines among those whose sound is in their segments. A variant whose
  sound is a rendition of its own (`EXT-X-MEDIA` with a URI) is chosen
  only when there is no other, and plays without sound for now.
- **As the network allows.** That variant is read first. Segments that
  come too slowly for it (the network giving less than 1.2 times its
  bandwidth on average, or for the last one with less than 6 s left to
  read) move the reader down at once, to the richest variant it gives
  1.5 times; never to a variant without pictures (Twitch offers a
  sound-only one). Four segments in a row
  that came 1.8 times as fast as the next variant up move it up one step.
  The new variant's playlist is read from the next segment's sequence
  number on: the picture changes size there, the decoder following, with
  no gap. Without it, a 1080p60 channel at 8 Mb/s on a connection that
  gives a little more stops again and again. In fragmented MP4 (some of
  Twitch's channels), each variant has an initialisation section of its
  own, which the stream, one demuxer opened once, can't take in after
  another: the variant is chosen on the first segment, before anything
  is read into the stream, and kept. Said in the log.
- **Live.** Joined three segments and 10 s from the end (from its start
  if it is shorter): close to live, with segments to spare. Three
  segments alone, as players often do, are 6 s on Twitch, too little to
  ride out one slow download. The playlist is reloaded once its last
  segment's duration has passed since the previous load began (half of it
  when nothing was new). Not its target duration, nor counted from when
  the segments were fetched: Twitch announces 6 s for segments of 2 s,
  and that wait left the reader behind the 6 s it was joined with, the
  picture stopping every few seconds.
  Segments are read in order, into the time-shift buffer, as they come.
  One that fails is
  asked again, a live one for as long as its own duration (it would
  still play in time), one of a playlist that ends for 30 s; then, or at
  once when the server no longer has it (404, 410), it is skipped (a live
  segment can expire between the playlist and the request). Segments
  that expired before they were read are skipped too, and said. It fails after 30 s without a new byte.
- **A recording** (a playlist that ends, `EXT-X-ENDLIST`, or that only
  grows, `EXT-X-PLAYLIST-TYPE:EVENT`) of MPEG-TS segments in the clear
  plays as a file, with its length, seeking anywhere and starting where
  asked (`matte_http::vod`). Its segments' sizes aren't known before they
  are read, and asking for each of hours of them would take long: each is
  given a place in the file in proportion to its duration, at three times
  its stream's bandwidth, and what it doesn't fill reads as MPEG-TS null
  packets, which the demuxer drops. The file's bytes follow its time:
  FFmpeg's bisection on timestamps lands near the time at once (a seek
  into a 4 h Twitch recording plays in half a second). The last segment
  takes its exact size (HEAD), so that the file ends with pictures. A
  segment is read by range from where it is asked, the next one opened
  halfway through it. One the server no longer has at its address is
  looked for in the playlist read again: Twitch renames the segments of a
  passage whose sound it cuts (`123.ts` to `123-muted.ts`), and passing
  over them would jump 10 s. One that grows is read again every three
  target durations in the background, and when the reading reaches its
  end; its length grows with it, in the progress the player tells (the
  demuxer keeps the one it had when opened, which nothing else reads).
  The variants of a master playlist whose segments line up with the one
  chosen (the same numbers, durations within 0.1 s: Twitch's; one that
  can't be read or doesn't is left out alone) are moved between as for a
  live channel, segment by segment, from how fast the segment playing
  came (the bytes over the time they took, `stream::Stream::fetched`)
  when the next one is opened; how much is left to play isn't known
  there, so the average alone decides. The places are sized for the best
  variant: any of them fills one. When they don't line up, the best one
  is read alone. A live channel's playlists, read to tell it isn't a
  recording, aren't asked for again. Other recordings
  (fragmented MP4, encrypted, ranges of one file) are read from their
  start to their end, 32 MB ahead at most, as a live channel.
- **What is in a segment.** MPEG-TS, or fragmented MP4 after its
  initialisation section (`EXT-X-MAP`, sent again when it changes). Byte
  ranges are asked for. AES-128 segments are decrypted (`aes`, `cbc`),
  their key fetched once with the channel's headers, the IV the
  playlist's or the segment's number. SAMPLE-AES and DRM aren't: the
  channel says so.
- **Discontinuities** (`EXT-X-DISCONTINUITY`: an ad, a programme spliced
  in): the times of the segments that follow are moved to go on from
  where the ones before ended, and stay moved until the next one: PTS,
  DTS and PCR in MPEG-TS (`matte_http::ts`), each track fragment's decode
  time in fragmented MP4 (`matte_http::mp4`, in the timescale the
  initialisation section gives its track). Times that start over
  otherwise read as pictures late by the time they went back, which the
  player drops. A change of size or rate there is the decoder's, as when
  the variant changes. Said in the log.
- **Twitch's ads** are left out. Twitch sends a channel in fragmented MP4
  and splices its ads in with an initialisation section of their own
  (another size, rate and timescale): the stream a channel is read as is
  one demuxer, opened once, which can't take in a second one. Twitch's
  playlists have tags of their own (`EXT-X-TWITCH-...`, dateranges of the
  `twitch-...` classes); its own segments say "live" after their duration
  (`EXTINF`), its ads something else. The times of the channel aren't
  moved after one: they are as far on as the ad lasted, which is the time
  that went by. The picture stands still for as long as the ad lasts,
  less what was read ahead, and the channel plays on. Twitch mostly
  splices an ad when a channel is joined from twitch.tv's page, and lets
  the embedded player join without one.
- **Fragmented MP4 without an index** (Twitch's segments have none): a
  source without a size is demuxed ignoring indexes
  (`AVFMT_FLAG_IGNIDX`), or FFmpeg reads the stream on to its end to
  index its fragments before it opens, which a live stream never reaches.
  The length FFmpeg gives it, how long the channel has been on, isn't
  one: a live stream has none.

## Pausing live TV

**Decision.** A channel can be paused, rewound and fast-forwarded within
what the box has kept of it, and sent back to live. What a channel sends
is kept from the viewer's first pause (or first rewind) on, in memory by
default, on disk when the policy says so (`policy/live.toml`). It goes
with the channel: zapping, Back and Home let it go.

- **A time-shift buffer** (`matte_http::timeshift`) sits between the
  network and FFmpeg, for both live readers (MPEG-TS and HLS). Its
  fetching side never waits: a live source is drained at its pace (a
  reader that stops no longer stops the connection, which the server
  would drop). Until the first pause, it keeps 8 MB behind the reader, as
  before. Armed, it keeps everything up to its limits, the oldest going
  first.
- **Limits** (`live.toml`): at most `max_minutes` (30), and in memory at
  most `max_ram_mb` (512) and `max_ram_share` (a quarter) of the memory
  available when the channel starts; memory wins over minutes. An HD
  channel at 8 Mb/s is about 60 MB a minute: 512 MB keep about 8 minutes
  of it, an SD channel the full 30. On disk (`store = "disk"`), one file
  in `disk_dir` of at most `max_disk_mb`, leaving `min_free_mb` free,
  written round and round; it is made at the first pause (what memory
  held goes into it), removed when the channel stops, and files left by
  a crash are removed with the next. Memory is the default: the box often
  boots from a USB stick, which writes would wear. `store = "off"`: live
  TV can't be paused.
- **A time line.** Each part kept has a place on a time line: when it
  arrived for an MPEG-TS stream (it comes at its pace), its segments'
  durations for HLS. A seek by time becomes a byte offset with it, and
  FFmpeg reads from there (`tav_seek_byte`): the picture starts again at
  the next keyframe, the sound before it dropped, the clock jumping to
  it, as when a channel is joined. Where the picture is on the line
  follows from its timestamps since the first picture (they run on, on a
  channel); where they jump, from where the demuxer reads.
- **Live** is as far behind the newest part as a channel plays when
  tuned: the 2 s pre-roll of an MPEG-TS stream, the three segments and 10 s an
  HLS playlist is joined from. A seek within a second of it is a seek to it.
- **Paused longer than what is kept**, the oldest part goes past the
  reader: on Play, it plays from 10 s after the oldest part kept (or a
  quarter of what is kept) and says so.
- **The player** says how far behind live it plays and how much is kept
  (`PlayerEvent::Timeshift`), when it opens, pauses, plays and seeks, and
  every second. It takes `PlayerCommand::SeekLive { behind_ms }` (0:
  live). A channel that can't be paused (off, a preview) never says it,
  and the shell keeps the keys of before.
- **The keys** are a title's (decisions 0026, 0030): Play/Pause (and OK
  while paused or behind live) pause and play; Left and Right move the
  playhead 10 s back and 30 s on in what is kept, the seek following when
  the viewer stops or presses OK; past the end is live. At live, OK still
  opens the channel list.
- **Going back to live**: Right past the end of what is kept, or Go to
  live, the first of the player's buttons while behind live (as Google TV
  shows one). It plays at once.
- **The banner behind live**: the LIVE pill turns grey and says how far
  behind ("−2:31"); the bar is what is kept, filled up to the playhead,
  with the time it shows under it and how far behind live on the right;
  the programme is the one on at the playhead. Paused, the controls stay
  up, and the screen saver waits (what is kept would go meanwhile).
- **Not kept:** previews, and the fragmented MP4 of some HLS channels
  (FFmpeg can't read MP4 from a byte): they pause, but don't seek.

**Why.**

- **From the first pause**, not from the tune: nothing is kept for a
  viewer who never pauses, which is most of the time on a box with
  little memory. Rewinding before any pause has only the few seconds
  kept behind the reader.
- **Arrival time rather than timestamps**: a stream that comes at its
  pace carries its own clock, and reading it costs nothing. Parsing PCRs
  would tie the buffer to MPEG-TS.
- **Memory by default, disk by policy**: a USB stick wears, and boxes
  differ in what they have. Boards set it in their rootfs overlay
  (`/etc/matte/policy/live.toml`).

## The preview

The channel focused in the Live tab plays, muted, in a window at the top
right, beside what is on it, as on Google TV.

- **Once focus rests.** The tab asks for it once focus has rested on a
  channel for 0.7 s, so that scrolling through the guide opens no stream
  per row. A system app can ask too: `SystemRequest::Preview { channel,
  rect }`, a channel and a rectangle of its stage.
- **When.** While the Live tab (or the app that asked) is on screen, not
  under the player, the keyboard or an app, the box awake, and nothing
  else plays. Watching takes the player; back in the tab, the preview
  plays again by itself. Another tab, or the app closing, ends it.
- **Muted.** `PlayerCommand::Open { muted: true }`: no sound decoded nor
  played, no sound device opened (a receiver doesn't switch for a
  preview), the clock is the system's.
- **Small frames, read by the shell.** The player makes its frames at the
  window's size (`Output`), in SDR, never on a display plane, and the
  display doesn't switch mode or go HDR. A thread of the shell reads the
  frame due by the media clock from the player's frame ring and draws it
  as an image over the tab (or the app's frame), its corners rounded. So it works the
  same on every backend (KMS, a desktop window, headless), and the full
  screen video path (decisions 0007, 0017) isn't involved. At 480x270 a
  frame is half a megabyte to convert, 25 times a second.
- **The same channel, the same way.** It is resolved as watching it is:
  its stream, or its provider asked (`ResolveChannel`), without a screen
  if need be. A channel that can't play shows its logo in the window, and
  says nothing.
- **One player.** The preview and watching share the player's session
  (one title at a time). Watching a channel opens it anew, full screen
  with sound, rather than taking over the preview's.

## The Live tab

Home's top bar has three tabs right of the logo: Home, Live and Apps.
Focusing one shows it; Down goes into it, and Up from its top (or Back)
comes back to the tabs. Under the bar, as Google TV's Live tab:

- **The top** describes what is focused: the channel (logo, number, name,
  favourite, LIVE), the programme, its time, what is left, its kinds, its
  description, and what OK does.
- **Filters:** All channels, Favourites (once there are some), each
  provider (when there are several), and each kind of channel (the
  playlist's groups, 12 at most).
- **On now:** what is on the filtered channels, those watched last first.
- **The guide:** channels down, time across, 2 h 30 on screen in half
  hours, with a line at now. Focus is a time on a row, so Up and Down keep
  the column. Left from what is on now goes to the channel, where OK makes
  it a favourite or not. OK on what is on now watches it; on a later
  programme it says when it starts (no reminders yet). Channel +/− page
  through the channels. Only the rows on screen are read from disk.
- **No channels yet:** why (channel apps are publishing; none publishes),
  and Open IPTV when it is there.
- **`tv://channel/<provider>/<id>` links** play the channel, the Live tab
  behind it.

## IPTV

- **A playlist** is an address (an IPTV service, HDHomeRun, tvheadend,
  Jellyfin's Live TV) or an `.m3u` file on a USB drive. A file is copied
  in, so the drive can go. Its guide is the address the viewer types, else
  the one the playlist names (`url-tvg`), else an `.xml`/`.xml.gz` file
  with the same name next to it on the drive.
- **Channels** take their ids from the playlist (`<playlist>/<tvg-id>`,
  else its name), so favourites survive a refresh. Their numbers come from
  `tvg-chno` when given, else from the order. `#EXTVLCOPT` user agent and
  referrer become headers. Streams other than http(s) (multicast `rtp://`)
  are counted and left out.
- **The guide** is read as it streams (quick-xml), gzip or not, at most
  96 MB, for the coming 7 days. It is matched by `tvg-id`, else by name.
- **Logos** are downloaded once into the app's folder (400 a refresh at
  most), if the box can decode them: SVG can't be.
- **When it is read:** when the shell asks, when the app opens and it is
  12 h old, and on Update now. A playlist that can't be fetched keeps the
  channels it gave last time, and says why.

## Why

- **Providers rather than a guide that knows sources.** A tuner, a
  service and a playlist differ in everything but what the viewer sees: a
  channel and what is on it. The guide, the player, Home and favourites
  stay the same for each.
- **A tab of Home rather than an app.** Live TV is where a TV starts, as
  much as Home: one key from it, not a tile among the apps. An app is a
  process drawing the whole screen, so it can't be a tab under Home's
  bar. In the shell, the guide reads what the shell keeps without the
  system news, and Home needs no On now row of its own: the tab is next
  to it.
- **The shell keeps, rather than providers serving on demand.** A guide
  that starts an app per provider whenever it opens would be slow, and
  each app would have to be up for the guide to draw. Published data
  costs a disk write when it changes, and nothing when it is read.
- **System-only Watch.** Zapping needs the channel list and the guide.
  Only the shell and system apps read those. A provider shows its own
  channels through the Live tab; other apps open a `tv://` link.

## Not yet

DASH; HLS sound in renditions of their own; watching on from the
preview without opening the channel again; keeping a channel from the tune (rewind before any pause);
seeking in what is kept of fMP4 HLS; DVB tuners; reminders and recordings; programme
pictures from XMLTV; parental ratings that lock a channel; numbers typed
on the remote to tune.
