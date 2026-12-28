/* The player's whole interface to FFmpeg and alsa-lib. See tav.c. */
#pragma once
#include <stdint.h>

typedef struct tav tav;
typedef struct tav_pcm tav_pcm;

enum { TAV_EOF = 0, TAV_VIDEO = 1, TAV_AUDIO = 2, TAV_SUBTITLE = 3 };

/* Track ids: a stream's index, or TAV_EXTERNAL + n for the n-th subtitle
 * file added. */
#define TAV_EXTERNAL 10000

struct tav_track {
    int id, type; /* TAV_AUDIO or TAV_SUBTITLE */
    char codec[32], lang[16], title[128];
    int channels;
    int is_default, forced, hearing_impaired;
    int bitmap;   /* picture subtitles (PGS, DVD, DVB) */
    int external; /* a subtitle file next to the video */
};

/* Where a title's bytes come from when it isn't a file: `read` returns the
 * bytes read, 0 at the end, < 0 on failure; `seek` returns the position, or
 * the size for whence TAV_SEEK_SIZE, < 0 if it can't; NULL for bytes that
 * only come in order (a pipe). */
#define TAV_SEEK_SIZE 0x10000
struct tav_io {
    void *opaque;
    int (*read)(void *opaque, uint8_t *buf, int len);
    int64_t (*seek)(void *opaque, int64_t pos, int whence);
};

struct tav_info {
    int64_t duration_us; /* 0 if unknown (live streams) */
    int width, height;   /* 0 without video */
    int fps_num, fps_den;
    int transfer; /* 0 SDR, 1 PQ (HDR10), 2 HLG */
    int hw;       /* video decoded in hardware (VA-API, or the Pis' V4L2 decoders) */
    int audio_channels, audio_rate;
    char video_codec[32], audio_codec[32], audio_lang[16], title[256];
    /* Details for the player's information panel. */
    char container[64];      /* "Matroska / WebM" */
    char video_profile[32];  /* "Main 10" */
    char pixel_format[32];   /* as coded: "yuv420p10le" */
    int bit_depth;
    char primaries[24], transfer_name[24], range[8];
    int64_t video_bitrate, audio_bitrate, bitrate; /* bit/s, 0 if unknown */
    char audio_profile[32];  /* "DTS-HD MA" */
    char audio_layout[64];   /* "5.1(side)" */
    char audio_sample_format[16];
    int audio_tracks, subtitle_tracks;
    int decode_threads;      /* software decoding threads */
    char hw_driver[160];     /* VA-API driver vendor string, or "V4L2 request API (hevc)" */
    char frame_format[32];   /* what the decoder hands out: "vaapi", "drm_prime", "yuv420p" */
    char frame_sw_format[32];/* frames copied from the GPU are in this format */
    int64_t frames_decoded, gpu_frames;
    char tone_map[64];       /* how HDR is tone-mapped: "Natural · PQ peak 1000 nits"; "" for SDR */
    /* HDR mastering metadata from the container (0 if it has none): the
     * display's R, G, B and white xy, its peak and black (nits), and the
     * content's MaxCLL and MaxFALL. */
    double mastering_xy[8];
    double mastering_max, mastering_min;
    int max_cll, max_fall;
    int64_t decode_errors; /* corrupt packets or frames skipped */
    int audio_bits; /* a sample as the file has it: 16, 24; 0 for lossy codecs */
};

/* ---- Frames for a display plane (no copy) ------------------------------
 * A frame decoded on the GPU can go to the screen as it is: the decoder's
 * surface, exported once as a DMA-BUF, on a KMS plane that scales it and
 * converts it to RGB. */
#define TAV_MAX_SURFACES 64
#define TAV_MAX_HELD 16

/* One decoder surface as DMA-BUFs: the fd (this process's) each plane is
 * in (the same one for every plane of a single buffer; -1 past `planes`),
 * its size, DRM format and modifier, and where its planes are. */
typedef struct tav_surface {
    int fd[4];
    uint32_t width, height, fourcc;
    uint64_t modifier;
    uint32_t planes;
    uint32_t offset[4], pitch[4];
} tav_surface;

/* Where a frame goes: the picture inside surface `surface`, onto the
 * screen (letterboxed), with its YCbCr matrix (0 BT.601, 1 BT.709, 2
 * BT.2020) and range. `transfer` 0: SDR, or in the screen's own HDR
 * signal; else (TONE_PQ, TONE_HLG) HDR the shell tone-maps for an SDR
 * screen (tav_set_shell_tone_map) with curve `tone` and the content's
 * `peak` (nits). */
typedef struct tav_plane_frame {
    int surface;
    int src_x, src_y, src_w, src_h;
    int dst_x, dst_y, dst_w, dst_h;
    int encoding, full_range;
    int transfer, tone;
    double peak;
} tav_plane_frame;

/* The last video frame for a plane: 1 and `pf` filled, the frame kept
 * alive in `hold` (0..TAV_MAX_HELD-1; the frame held there before is let
 * go); 0 if it can't go on a plane, `why` says why (then use tav_video);
 * <0 on error. HDR10 for an SDR screen is tone-mapped by the GPU (VA-API
 * video processing) into an NV12 BT.709 surface, which goes up instead. */
int tav_video_plane(tav *t, int hold, tav_plane_frame *pf, char *why, int whylen);
/* The surfaces exported so far; `generation` changes when the decoder's
 * surfaces do (the fds of the older ones are closed). */
int tav_plane_surfaces(tav *t, const tav_surface **list, uint64_t *generation);
/* The shell tone-maps HDR frames for an SDR screen itself (on its GPU,
 * decision 0044): HDR frames the GPU's video processing can't tone-map go
 * to tav_video_plane as they are, with what the shell needs to. */
void tav_set_shell_tone_map(tav *t, int on);
/* Let every held frame go (no frame is on a plane any more). */
void tav_plane_release(tav *t);
/* Let the frame held in `hold` go. */
void tav_plane_release_one(tav *t, int hold);
/* Why the last video frame can't go on a plane (1, `why` filled), or 0 if
 * it can, as far as can be known without exporting it: decoded in
 * software without a usable display plane format, or HDR for an SDR screen
 * that neither the GPU nor the shell can tone-map. */
int tav_plane_blocker(tav *t, char *why, int whylen);
/* Whether the next tav_video_plane call will replace the software surface
 * table (new resolution or format): callers wait for queued plane frames
 * in the ring to drain first so earlier frames keep valid surface entries. */
int tav_plane_needs_drain(tav *t);

/* Subtitles of the last video frame as a layer of their own (for frames on
 * a plane, which can't be drawn into): 0 if none shows, else a value that
 * changes whenever what shows does. Lays them out; call before
 * tav_subtitle_draw. */
int64_t tav_subtitle_sig(tav *t);
/* Draw them onto `dst` (out_w x out_h premultiplied ARGB8888, clear where
 * nothing was drawn; colours in the HDR signal while frames are in it):
 * 1 if anything was, its rows in [*y0, *y1). */
int tav_subtitle_draw(tav *t, uint8_t *dst, int stride, int *y0, int *y1);

/* A codec for a stateful V4L2 M2M decoder: FFmpeg's name for it ("h264",
 * "mpeg2video"), and the largest picture it decodes (coded size, in
 * pixels). Only 8-bit 4:2:0 streams go to it. */
struct tav_m2m {
    const char *codec;
    int max_width, max_height;
};

/* Whether `m2m` (`n` codecs) gives a stream of `codec` (FFmpeg's name), of
 * this coded size and pixel format ("" if unknown), to a V4L2 M2M decoder. */
int tav_m2m_takes(const struct tav_m2m *m2m, int n, const char *codec, int width, int height, const char *pix_fmt);

/* The name of the decoder a video of `codec` (FFmpeg's name) opens with
 * when the CPU must not decode it, on a device of type `device` ("vaapi",
 * "drm"); NULL if none decodes it there. */
const char *tav_decoder_on(const char *codec, const char *device);

/* What decodes on this box, for apps asking before they play (decision
 * 0067). */

/* FFmpeg's default decoder of `codec` (FFmpeg's name, "hevc", "aac"), the
 * one a title opens with when nothing else takes it; NULL if FFmpeg has
 * none. `*hardware`: it decodes on a device of its own, not the CPU. */
const char *tav_default_decoder(const char *codec, int *hardware);

/* Whether FFmpeg has a stateful V4L2 M2M decoder for `codec`
 * ("h264_v4l2m2m"). */
int tav_has_m2m_decoder(const char *codec);

/* A profile of a codec the GPU decodes through VA-API: FFmpeg's name of
 * the codec, the profile's ("main10", "high"), and the largest picture it
 * decodes (0: not said). */
struct tav_va_profile {
    char codec[16];
    char profile[24];
    int max_width, max_height;
};

/* The profiles the GPU behind `device` (a render node; NULL: libva's
 * default) decodes through VA-API, `n` at most into `out`: how many, or
 * <0 if VA-API doesn't open there (or isn't built in): titles then try
 * the DRM device. */
int tav_va_profiles(const char *device, struct tav_va_profile *out, int n);

/* Whether FFmpeg's DRM device opens on `device` (NULL: the first card):
 * where the V4L2 request API's decoders hand their frames. */
int tav_drm_opens(const char *device);

/* Whether a V4L2 decoder takes `codec` (FFmpeg's name): a stateless one
 * (the request API, `stateless`) or a stateful memory-to-memory one. 1 if
 * one does, with the largest coded picture it says it takes in `*max_w`
 * and `*max_h` (0 if it doesn't say). */
int tav_v4l2_decodes(const char *codec, int stateless, int *max_w, int *max_h);

/* How a source is opened. `format`: the demuxer to use, when it can't be
 * told from the bytes ("hevc", "ac3", "srt"); NULL probes. `fps_*`: the
 * frame rate of raw video, which has no timestamps (0: the demuxer's).
 * `no_video`, `no_audio`: leave that stream out, it comes from another
 * source. */
struct tav_open_opts {
    int hwaccel;
    const char *format;
    int fps_num, fps_den;
    int no_video, no_audio;
    /* Opening a path (no `io`): the protocols it may use, comma-separated
     * ("file"); NULL: FFmpeg's default. */
    const char *protocols;
    /* The render node to decode on ("/dev/dri/renderD129"): the GPU that
     * drives the screen. NULL: libva's default, the first one. */
    const char *hw_device;
    /* Codecs a stateful V4L2 memory-to-memory decoder takes (FFmpeg's
     * `<codec>_v4l2m2m`, the Raspberry Pi 3's firmware decoder: decision
     * 0053), tried before the GPU's when `hwaccel` is on; `n_m2m` of them. */
    const struct tav_m2m *m2m;
    int n_m2m;
    /* Video the CPU must not decode (issue #126), when `hwaccel` is on:
     * every codec with `no_software_all`, else the `n_no_software` codecs
     * listed (FFmpeg's names, "hevc"). A stream of one of them that no
     * hardware decoder takes fails with TAV_ENOSOFTWARE: tav_open_ex when
     * it is known then (no hardware decoder for it, or HDR video whose
     * first frame is decoded at open), else tav_next at its first frame. */
    int no_software_all;
    const char *const *no_software;
    int n_no_software;
    /* Read at most this many bytes to learn what the streams are; 0:
     * FFmpeg's default (5 MB, or 5 s of sound: too long to wait for a source
     * made in real time). */
    int probe_bytes;
    /* KMS card device ("/dev/dri/card2") and the video plane's DRM fourccs
     * for exporting software-decoded YUV frames as linear DMA-BUFs. */
    const char *plane_card;
    const uint32_t *plane_formats;
    int n_plane_formats;
};

/* The video can't be decoded but by the CPU, and the options keep the CPU
 * from decoding it (tav_open_opts.no_software): FFmpeg's error tag 'NOSW'.
 * tav_open_ex says "software video decoding is off for <codec>". */
#define TAV_ENOSOFTWARE (-0x57534F4E)

/* `hwaccel`: decode video in hardware when it can (a V4L2 M2M decoder the
 * options list, else VA-API, else DRM-PRIME). */
/* `io` (may be NULL): read the title through it, not from `url`; it must
 * outlive the tav. */
tav *tav_open(const char *url, const struct tav_io *io, int hwaccel, char *err, int errlen);
tav *tav_open_ex(const char *url, const struct tav_io *io, const struct tav_open_opts *opts, char *err, int errlen);
void tav_close(tav *t);
void tav_info(tav *t, struct tav_info *info);
/* Video frames are scaled to fit w x h (BGRX), with black bars. */
int tav_set_video_output(tav *t, int w, int h);
/* Audio as interleaved samples at `rate`, 2, 6 or 8 channels in ALSA
 * order: S16 for `bits` 16, S32 for 24 or 32. Returns the channel count
 * used. */
int tav_set_audio_output(tav *t, int rate, int channels, int bits);
/* Decode until the next frame: TAV_VIDEO, TAV_AUDIO (pts in *pts_us, from
 * the file's start), TAV_EOF, <0 error: the file can't be read further, a
 * decoder failed everything for a long run (corrupt packets and frames
 * are skipped and counted in tav_info.decode_errors), or the video came to
 * the CPU, which the options keep from decoding it (TAV_ENOSOFTWARE). */
int tav_next(tav *t, int64_t *pts_us);
/* The last video frame, converted into dst (out_w x out_h, `stride` bytes per row). */
int tav_video(tav *t, uint8_t *dst, int stride);
/* As tav_video, but HDR for an SDR screen that the shell tone-maps
 * (tav_set_shell_tone_map) is left for it to: written as XV30 (packed
 * 10-bit Y'CbCr 4:4:4, Cb in the low bits, then Y, then Cr; the bars black
 * in its codes), its subtitles not drawn in (tav_subtitle_sig and
 * tav_subtitle_draw make them a layer), and `pf` says how to convert it
 * (encoding, range, transfer, curve, peak). pf->transfer 0: converted as
 * tav_video does. pf->dst_*: where the picture is, either way. Software decoding and the
 * Pis' SAND frames (copied out first) get to the shell's shader this way. */
int tav_video_ex(tav *t, uint8_t *dst, int stride, tav_plane_frame *pf);
/* The last audio frame, converted; returns frames (valid until the next call). */
int tav_audio(tav *t, const void **data);
/* Seek to the keyframe at or before `us` (from the file's start); video
 * frames nothing refers to are skipped until near `us`. */
int tav_seek(tav *t, int64_t us);
/* Read from byte `pos` on: decoding starts again at the next keyframe. */
int tav_seek_byte(tav *t, int64_t pos);
/* How HDR frames are brought to SDR from the next one on: TONE_NATURAL,
 * TONE_BRIGHT, TONE_FILMIC or TONE_REFERENCE (tonemap.h). */
void tav_set_tone_mapping(tav *t, int profile);
/* The screen's signal: 0 SDR (HDR frames are tone-mapped, BGRX), or 1 PQ /
 * 2 HLG: frames in that transfer are sent as they are, XRGB2101010 BT.2020,
 * subtitles converted into it. */
void tav_set_hdr_output(tav *t, int transfer);

/* Every tag of the file, then of the audio stream in use (Ogg and Opus keep
 * theirs there), as FFmpeg names them: `cb` is called for each. */
void tav_tags(tav *t, void (*cb)(void *opaque, const char *key, const char *value), void *opaque);
/* The picture the file carries (cover art), as the file has it (JPEG,
 * PNG...): the front cover if one says it is, else the first. Returns its
 * length, 0 without one; `data` is valid until tav_close. */
int tav_cover(tav *t, const uint8_t **data);

/* Audio and subtitle tracks, up to `max`; returns how many. */
int tav_tracks(tav *t, struct tav_track *out, int max);
/* The tracks in use (subtitle -1: none). */
void tav_selected(tav *t, int *audio, int *subtitle);
/* Switch the audio track; the output format stays. Seek afterwards so the
 * new track's sound starts where the picture is. */
int tav_select_audio(tav *t, int id);
/* Passthrough: `mode` "ac3", "eac3", "dts" (the core), "dtshd-ma" or
 * "truehd" sends the audio track as it is, in IEC 61937 bursts (tav_audio
 * gives them as S16_LE frames, *channels at *rate); NULL decodes it again
 * (call tav_set_audio_output). The mode must suit the track's codec. */
int tav_set_passthrough(tav *t, const char *mode, int *rate, int *channels);
/* Show subtitle track `id` (-1: none), drawn into the frames by tav_video.
 * Seek afterwards so an embedded track's packets around now are read. */
int tav_select_subtitle(tav *t, int id);
/* A text subtitle file (SRT, ASS, WebVTT) as one more track. Returns its
 * id, or <0. */
int tav_add_subtitle_file(tav *t, const char *path, const char *lang, const char *title, char *err, int errlen);
/* A text subtitle source (SRT, ASS, WebVTT, or a container with such a
 * stream) as one more track, read whole: from `url`, or through `io` (it
 * is only used during the call). `format` as in tav_open_opts; every event
 * is moved by `offset_us`. Returns its id, or <0. */
int tav_add_subtitle(tav *t, const char *url, const struct tav_io *io, const char *format, int64_t offset_us,
                     const char *lang, const char *title, int forced, int hearing_impaired, char *err, int errlen);
/* Take a track added so (or as a file) away: nothing lists it any more, its
 * id is not used again. Showing, it goes off. */
int tav_remove_subtitle(tav *t, int id);
/* The video has no timestamps (raw video): its frames are timed from the
 * frame rate, and a seek goes back to the start. */
int tav_no_timestamps(tav *t);
/* Font for text subtitles that name none the file carries. */
void tav_set_subtitle_font(tav *t, const char *path);
/* The viewer's look for text subtitles (decision 0050): `scale` on their
 * size, authored ASS included; for plain text (SRT, WebVTT, ...) the text's
 * colour (0xRRGGBB) and what is behind it. Picture subtitles keep theirs. */
enum { TAV_SUB_OUTLINE, TAV_SUB_SHADOW, TAV_SUB_BOX_SEMI, TAV_SUB_BOX };
void tav_set_subtitle_style(tav *t, double scale, uint32_t rgb, int background);
/* How bright every subtitle (pictures too) is in an HDR signal: its
 * white's light, nits; 0 is the reference white (203, BT.2408). */
void tav_set_subtitle_hdr_white(tav *t, double nits);
/* What the source knows that the container doesn't say (a disc's
 * playlist or IFO), right after opening. The stream whose AVStream.id is
 * `id` (an MPEG-TS PID, an MPEG-PS sub-stream) is in language `lang`. */
void tav_set_stream_language(tav *t, int id, const char *lang);
/* The title lasts this long (µs), whatever the container suggests. */
void tav_set_duration(tav *t, int64_t us);
/* DVD subpictures are drawn in these colours (0xRRGGBB). */
void tav_set_dvd_palette(tav *t, const uint32_t palette[16]);

/* `bits`: 16 (S16_LE) or 24/32 (S32_LE), as tav_set_audio_output. `dev`
 * is any ALSA name ("plughw:0,3"). */
tav_pcm *tav_pcm_open(const char *dev, int rate, int channels, int bits, char *err, int errlen);
/* An HDMI or S/PDIF output for passthrough: its IEC958 status (control
 * `ctl_index` of `card`) set to non-audio while it is open, hw:card,device
 * opened as S16_LE with `channels` at `rate` (tav_set_passthrough's). */
tav_pcm *tav_pcm_open_iec(int card, int device, int ctl_index, int rate, int channels, char *err, int errlen);
int tav_pcm_write(tav_pcm *p, const void *data, int frames);
int64_t tav_pcm_delay_us(tav_pcm *p);
void tav_pcm_drop(tav_pcm *p);
void tav_pcm_drain(tav_pcm *p);
void tav_pcm_close(tav_pcm *p);
void tav_strerror(int e, char *buf, int len);
