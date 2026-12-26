/*
 * tav: the narrow C layer between matte-player and FFmpeg / alsa-lib.
 *
 * Rust only sees the functions in tav.h: plain integers, pointers and
 * buffers, no FFmpeg struct layouts. That keeps the player independent of
 * FFmpeg's ABI (the image has 6.1, desktops have newer) and of bindgen.
 *
 * What lives here is mechanics only: demux, decode (VA-API when the GPU
 * has it, the SoC's V4L2 decoders on the Raspberry Pis, software
 * otherwise), scale to the screen, convert audio, ALSA writes. Every decision (which stream, which device, when a frame is
 * shown, A/V sync) is made in Rust.
 */
#include "tav.h"
#include "tonemap.h"

#include <alsa/asoundlib.h>
#include <ass/ass.h>
#include <libavcodec/avcodec.h>
#include <libavformat/avformat.h>
#include <libavutil/channel_layout.h>
#include <libavutil/hwcontext.h>
#include <libavutil/hwcontext_drm.h>
#include <unistd.h>
#ifdef TAV_VAAPI
#include <libavutil/hwcontext_vaapi.h>
#include <va/va.h>
#include <va/va_drmcommon.h>
#include <va/va_vpp.h>
#else
typedef unsigned int VASurfaceID;
#endif
#include <libavutil/imgutils.h>
#include <libavutil/mastering_display_metadata.h>
#include <libavutil/opt.h>
#include <libswresample/swresample.h>
#include <libswscale/swscale.h>
#include <dlfcn.h>
#include <drm/drm.h>
#include <drm/drm_mode.h>
#include <errno.h>
#include <fcntl.h>
#include <linux/dma-buf.h>
#include <math.h>
#include <libavutil/pixdesc.h>
#include <stdarg.h>
#include <stdio.h>
#include <string.h>
#include <dirent.h>
#include <linux/videodev2.h>
#include <sys/ioctl.h>
#include <sys/mman.h>

#define DRM_FOURCC(a, b, c, d) ((uint32_t)(a) | (uint32_t)(b) << 8 | (uint32_t)(c) << 16 | (uint32_t)(d) << 24)
#define FOURCC_YU12 DRM_FOURCC('Y', 'U', '1', '2')
#define FOURCC_NV12 DRM_FOURCC('N', 'V', '1', '2')
#define FOURCC_S010 DRM_FOURCC('S', '0', '1', '0')
#define FOURCC_P010 DRM_FOURCC('P', '0', '1', '0')

/* Decoding errors in a row (one decoder) before a title is given up on:
 * a few seconds of video that won't decode at all. */
#define MAX_DECODE_ERRORS 100

/* Picture subtitles (PGS, DVD, DVB) decoded ahead of the video, each with
 * the time it shows; drawn into the frames they cover. */
#define MAX_BSUBS 32
struct bsub {
    AVSubtitle sub;
    int64_t start_us, end_us; /* end: INT64_MAX until the next one */
};

/* One event of a subtitle file, as libass takes it. */
struct ext_event {
    char *line;
    long long start_ms, dur_ms;
};

/* A text subtitle file next to the video, read whole when added. */
struct ext_sub {
    char lang[16], title[128], codec[32];
    int forced, hearing_impaired;
    /* Taken away (tav_remove_subtitle): its id stays, nothing is listed. */
    int removed;
    char *header;
    int header_size;
    struct ext_event *ev;
    int nev;
};

struct tav {
    AVFormatContext *fmt;
    /* Not a file: where its bytes come from, and FFmpeg's side of it. */
    struct tav_io io;
    AVIOContext *pb;
    int vi, ai; /* stream indexes, -1 if none */
    AVCodecContext *vdec, *adec;
    AVBufferRef *hw;
    int hw_active;
    AVPacket *pkt;
    AVFrame *frame, *sw;
    int eof_sent;
    /* The file's start time (fmt->start_time, 0 if unknown), in µs: taken
     * off every timestamp handed out, so a title starts at 0 (MPEG-TS
     * starts at 1.4 s, or anywhere), and put back on seeks. */
    int64_t start_us;
    /* Packets the decoders refused, or frames they failed: skipped. In a
     * row (per decoder) only up to MAX_DECODE_ERRORS, then the title is
     * given up on. */
    int64_t decode_errors;
    int verr_run, aerr_run;
    /* Raw video (an .hevc file) has no timestamps: its frames are numbered,
     * and timed from the frame rate. A seek goes back to the start and the
     * frames before the target are decoded and dropped by the caller. */
    int synth;
    int64_t synth_n;
    AVRational synth_fps;
    /* After a seek: video packets before this time (µs) are decoded only
     * to reach it, without their non-reference frames (skip_frame). */
    int64_t skip_until;
    /* video output */
    struct SwsContext *sws;
    /* What `sws` was made for: source size, format, colours; output size;
     * HDR (to RGB48 for tone mapping) or not. */
    int sws_key[8];
    /* HDR frames: scaled into `hdr_buf` (RGB48), then tone-mapped into the
     * output with `tone_profile`. The content's peak brightness comes from
     * its metadata, as soon as some is seen. */
    struct tone_map *tm;
    uint16_t *hdr_buf;
    size_t hdr_size;
    int tone_profile;
    double hdr_peak;
    /* The screen's signal (tav_set_hdr_output): 0 SDR, else TONE_PQ or
     * TONE_HLG. HDR frames in it are sent as they are, 10-bit. */
    int out_transfer;
    /* HDR metadata from the first frame (HEVC SEI), for files whose
     * container has none: what the TV is told when it switches to HDR. */
    AVMasteringDisplayMetadata first_md;
    AVContentLightMetadata first_cll;
    int has_first_md, has_first_cll;
    char tone_desc[64];
    int out_w, out_h;
    /* Last decoded video frame: on the GPU (VAAPI) or in system memory.
     * A GPU frame is copied out only when it is shown (tav_video), into
     * `sw`, whose buffers are kept from frame to frame. */
    AVFrame *vlast;
    /* Frames on a display plane (tav_video_plane): the decoder's surfaces
     * as DMA-BUFs (exported once each, for the pool `gpool`), and the
     * frames kept alive while the screen may show them. Each is known by
     * its VA surface, or (DRM-PRIME) the fd of its first buffer. */
    uintptr_t gid[TAV_MAX_SURFACES];
    tav_surface gsurf[TAV_MAX_SURFACES];
    int ngsurf;
    /* The pool the table is for: a reference, so that it can't be freed
     * and another made at the same address while the table names its
     * surfaces. */
    AVBufferRef *gpool;
    uint64_t ggen;
    AVFrame *held[TAV_MAX_HELD];
    /* Software-decoded YUV on a display plane: linear dumb buffers allocated
     * on `plane_card` and exported as DMA-BUFs. */
    char plane_card[128];
    uint32_t plane_formats[64];
    int n_plane_formats;
    int plane_fd;
    int sw_plane_failed;
    char sw_plane_why[128];
    int sw_w, sw_h;
    uint32_t sw_fourcc;
    struct {
        int idx; /* index in gsurf[], -1 until allocated */
        uint32_t handle;
        uint8_t *map;
        size_t map_size;
    } sw_bufs[TAV_MAX_HELD];
    /* HDR frames for an SDR screen tone-mapped on the GPU (VA-API video
     * processing) into surfaces of `vpp_frames` (NV12, BT.709), which go
     * on the plane instead of the decoder's. `vpp_state`: 0 not tried yet,
     * 1 ready for `vpp_w` x `vpp_h`, -1 the GPU can't (`vpp_why`). The
     * HDR10 metadata the driver reads while processing is `vpp_md`. */
    int vpp_state, vpp_w, vpp_h;
    /* The shell tone-maps (tav_set_shell_tone_map). */
    int shell_tone_map;
    unsigned int vpp_config, vpp_context; /* VAConfigID, VAContextID */
    AVBufferRef *vpp_frames;
    char vpp_why[96];
#ifdef TAV_VAAPI
    VAHdrMetaDataHDR10 vpp_md;
#endif
    /* Output buffers whose black bars are already drawn for the current
     * picture geometry (the bars never change while it stays the same). */
    uint8_t *barred[16];
    int nbarred, bar_key[3];
    uint32_t bar_black; /* their colour (XV30 black differs from RGB's) */
    /* audio output */
    SwrContext *swr;
    int out_rate, out_ch, out_bits;
    uint8_t *abuf;
    size_t abuf_size;
    int perm[8];
    int req_ch; /* channels asked for: kept when the audio track changes */
    /* Passthrough (tav_set_passthrough): the audio track's packets go into
     * an IEC 61937 muxer instead of the decoder; its bursts wait in `iec`
     * (from the packet at `iec_pts` on) for tav_audio. */
    AVFormatContext *spdif;
    char pt_mode[16];
    int pt_rate, pt_ch;
    uint8_t *iec;
    size_t iec_len, iec_cap;
    int64_t iec_pts;
    /* The next packet into the muxer starts a new burst: its time is the
     * burst's (TrueHD's muxer holds 24 packets before a burst comes out). */
    int iec_pts_pending;
    int64_t iec_seq; /* the muxer's packet timestamps: a count */
    int64_t vpts_us, apts_us;
    /* Subtitles: the track shown (a stream index, TAV_EXTERNAL + n for a
     * file, -1 for none). Text goes through libass, pictures are kept in
     * `bsubs`; both are drawn into the frames by tav_video. */
    int si;
    AVCodecContext *sdec;
    int sbitmap;
    struct bsub bsubs[MAX_BSUBS];
    int nbsubs;
    ASS_Library *ass;
    ASS_Renderer *assr;
    ASS_Track *asst;
    /* Subtitles as a layer: libass's images of the last tav_subtitle_sig,
     * and a count bumped whenever they change. */
    ASS_Image *ass_imgs;
    int64_t ass_sig;
    int ass_key[6]; /* geometry the renderer is set up for */
    char font[512];
    /* The viewer's look for text subtitles (decision 0050): a factor on
     * their size (0: as given), and for plain text (not authored ASS) a
     * colour and a background (TAV_SUB_*). */
    double style_scale;
    uint32_t style_rgb;
    int style_background;
    /* Every subtitle's white in an HDR signal, nits (0: the reference,
     * TONE_SDR_WHITE). */
    double style_hdr_white;
    /* The shown track is authored ASS/SSA: only the size is the viewer's. */
    int sub_authored;
    struct ext_sub *ext;
    int next;
    /* For the information panel. */
    int64_t frames_decoded, gpu_frames;
    int last_format, last_sw_format;
    char hw_driver[160];
    /* The hardware decoder in use (see struct hw_backend); NULL: software. */
    const struct hw_backend *be;
    /* The CPU must not decode the video (tav_open_opts.no_software), and
     * it came to it: tav_next fails from then on. */
    int no_sw, sw_refused;
    /* The video is on a decoder that only works on the GPU (AV1's): the
     * CPU's, to go on with if the GPU turns the video down (to_cpu). */
    const AVCodec *cpu_codec;
    int to_cpu;
};

static void err_str(int e, char *err, int len) {
    if (err && len > 0)
        av_strerror(e, err, len);
}

/* A hardware decoder: what differs between the kinds of hardware FFmpeg
 * decodes on (rendering plan 1.2; decisions 0044 to 0046), behind one
 * interface. The rest of this file only asks the backend in use (`t->be`),
 * chosen when the video decoder opens: the first in `backends` whose
 * device opens on the shell's render node. Software decoding has none.
 * Whatever the backend, a frame reaches the rest of the system the same
 * way: a table of DMA-BUF surfaces (tav_surface) for display planes and
 * the shell's shader, or pixels in system memory. */
struct hw_backend {
    /* For the log: "VA-API". */
    const char *name;
    /* The FFmpeg device it opens on the render node, and the format of the
     * frames it decodes into. */
    enum AVHWDeviceType device;
    enum AVPixelFormat format;
    /* What decodes, for the information panel ("Intel iHD driver ..."). */
    void (*describe)(tav *t, char *out, int len);
    /* The frame copied into `t->sw` its own faster way; 0 if done. NULL,
     * or <0: FFmpeg's copy (av_hwframe_transfer_data). */
    int (*download)(tav *t, const AVFrame *f);
    /* The table index of the frame's surface, exported as DMA-BUFs the
     * first time it is seen; <0 if it can't be (`why`). */
    int (*export_surface)(tav *t, const AVFrame *f, char *why, int whylen);
    /* Before the display reads surface `i` of frame `f`. NULL: a frame is
     * done when the decoder hands it out. */
    void (*sync)(tav *t, const AVFrame *f, int i);
    /* HDR frame `f` tone-mapped for an SDR screen by the hardware, into a
     * frame of its own that can go on a plane: 0 if it can (`blocker`),
     * then the frame (`tone_map`, NULL with `why`). NULL: it can't. */
    int (*tone_blocker)(tav *t, const AVFrame *f, int transfer, char *why, int whylen);
    AVFrame *(*tone_map)(tav *t, const AVFrame *f, double peak, char *why, int whylen);
    /* Let go of what tone mapping holds (title closed, TV in HDR). */
    void (*release)(tav *t);
    /* The shell's shader imports its surfaces plane by plane (NV12, P010;
     * NV12 and P030 in Broadcom's SAND layout), so it can tone-map them. */
    int shader_imports;
};

#ifdef TAV_VAAPI
static const struct hw_backend va_backend;
#endif
static const struct hw_backend drm_backend;
static const struct hw_backend m2m_backend;

/* Tried in this order. A stateful V4L2 M2M decoder (m2m_backend) isn't
 * among them: it is a decoder of its own, chosen by codec before these
 * (open_m2m). */
static const struct hw_backend *const backends[] = {
#ifdef TAV_VAAPI
    &va_backend,
#endif
    &drm_backend,
};

/* A frame the hardware decoded (still in its memory). */
static int hw_frame(const tav *t, const AVFrame *f) {
    return t->be && f->format == t->be->format;
}

static void hw_release(tav *t) {
    if (t->be && t->be->release)
        t->be->release(t);
}

static enum AVPixelFormat get_hw_format(AVCodecContext *ctx, const enum AVPixelFormat *fmts) {
    struct tav *t = ctx->opaque;
    for (const enum AVPixelFormat *p = fmts; *p != AV_PIX_FMT_NONE; p++)
        if (*p == t->be->format)
            return *p;
    /* The hardware can't decode this one: let FFmpeg fall back to
     * software (the first format that isn't a hardware one), unless the
     * CPU must not decode it (tav_next fails before it does). A V4L2 M2M
     * decoder is the hardware whatever memory its frames are in. */
    t->hw_active = 0;
    if (t->no_sw && t->be != &m2m_backend)
        t->sw_refused = 1;
    /* FFmpeg's own AV1 decoder has no software to fall back to: another
     * decoder takes over (video_on_cpu). */
    t->to_cpu = t->cpu_codec != NULL;
    for (const enum AVPixelFormat *p = fmts; *p != AV_PIX_FMT_NONE; p++) {
        const AVPixFmtDescriptor *d = av_pix_fmt_desc_get(*p);
        if (d && !(d->flags & AV_PIX_FMT_FLAG_HWACCEL))
            return *p;
    }
    return fmts[0];
}

/* Whether the options keep the CPU from decoding video of `codec`
 * (FFmpeg's name, "hevc"): only when it may be decoded in hardware. */
static int software_refused(const struct tav_open_opts *o, const char *codec) {
    if (!o || !o->hwaccel)
        return 0;
    if (o->no_software_all)
        return 1;
    for (int i = 0; i < o->n_no_software; i++)
        if (o->no_software[i] && !strcmp(o->no_software[i], codec))
            return 1;
    return 0;
}

/* Whether `codec` may decode on a device of `type` given to it
 * (hw_device_ctx). Not: it decodes in software, or finds a device of its
 * own (a V4L2 M2M decoder, only for the codecs listed: open_m2m). */
static int may_decode_on(const AVCodec *codec, enum AVHWDeviceType type) {
    const AVCodecHWConfig *cfg;
    for (int i = 0; (cfg = avcodec_get_hw_config(codec, i)); i++)
        if ((cfg->methods & AV_CODEC_HW_CONFIG_METHOD_HW_DEVICE_CTX) && cfg->device_type == type)
            return 1;
    return 0;
}

/* The decoder of `codec`'s video that may decode on a device of `type`:
 * `codec` itself, else another FFmpeg has for it. AV1's default one is
 * dav1d, software only; the one that uses the GPU is FFmpeg's own ("av1").
 * NULL: none, only the CPU could. */
static const AVCodec *decoder_on(const AVCodec *codec, enum AVHWDeviceType type) {
    if (may_decode_on(codec, type))
        return codec;
    void *it = NULL;
    const AVCodec *c;
    while ((c = av_codec_iterate(&it)))
        if (c->id == codec->id && av_codec_is_decoder(c) && may_decode_on(c, type))
            return c;
    return NULL;
}

const char *tav_decoder_on(const char *codec, const char *device) {
    const AVCodecDescriptor *d = avcodec_descriptor_get_by_name(codec);
    const AVCodec *c = d ? avcodec_find_decoder(d->id) : NULL;
    enum AVHWDeviceType type = av_hwdevice_find_type_by_name(device);
    if (!c || type == AV_HWDEVICE_TYPE_NONE)
        return NULL;
    c = decoder_on(c, type);
    return c ? c->name : NULL;
}

/* The stateful V4L2 M2M decoder FFmpeg has for `id` ("h264_v4l2m2m"),
 * NULL if none: FFmpeg lists it after the software one, which
 * avcodec_find_decoder returns. */
static const AVCodec *m2m_decoder(enum AVCodecID id) {
    static const char suffix[] = "_v4l2m2m";
    void *it = NULL;
    const AVCodec *c;
    while ((c = av_codec_iterate(&it))) {
        size_t n = strlen(c->name);
        if (c->id == id && av_codec_is_decoder(c) && n > sizeof suffix - 1 &&
            !strcmp(c->name + n - (sizeof suffix - 1), suffix))
            return c;
    }
    return NULL;
}

/* Whether `m2m` (`n` codecs) gives `codec` (FFmpeg's name, "h264") to a
 * V4L2 M2M decoder for a stream of this coded size and pixel format
 * ("yuv420p"; "" if unknown, then tried): within its limits, and 8-bit
 * 4:2:0, all the firmware decoders take. */
int tav_m2m_takes(const struct tav_m2m *m2m, int n, const char *codec, int width, int height, const char *pix_fmt) {
    for (int i = 0; i < n; i++) {
        if (!m2m[i].codec || strcmp(m2m[i].codec, codec))
            continue;
        if (width > m2m[i].max_width || height > m2m[i].max_height)
            return 0;
        return !*pix_fmt || !strcmp(pix_fmt, "yuv420p") || !strcmp(pix_fmt, "yuvj420p");
    }
    return 0;
}

const char *tav_default_decoder(const char *codec, int *hardware) {
    const AVCodecDescriptor *d = avcodec_descriptor_get_by_name(codec);
    const AVCodec *c = d ? avcodec_find_decoder(d->id) : NULL;
    *hardware = c && (c->capabilities & AV_CODEC_CAP_HARDWARE);
    return c ? c->name : NULL;
}

int tav_has_m2m_decoder(const char *codec) {
    const AVCodecDescriptor *d = avcodec_descriptor_get_by_name(codec);
    return d && m2m_decoder(d->id);
}

int tav_drm_opens(const char *device) {
    AVBufferRef *hw = NULL;
    if (av_hwdevice_ctx_create(&hw, AV_HWDEVICE_TYPE_DRM, device, NULL, 0) < 0)
        return 0;
    av_buffer_unref(&hw);
    return 1;
}

#ifdef TAV_VAAPI
/* VA-API's profiles, by FFmpeg's codec name and Matte's profile name
 * (dev.mattetv.player.v1.varlink). */
static const struct {
    VAProfile va;
    const char *codec, *profile;
} va_profiles[] = {
    {VAProfileMPEG2Simple, "mpeg2video", "simple"},
    {VAProfileMPEG2Main, "mpeg2video", "main"},
    {VAProfileMPEG4Simple, "mpeg4", "simple"},
    {VAProfileMPEG4AdvancedSimple, "mpeg4", "advanced_simple"},
    {VAProfileMPEG4Main, "mpeg4", "main"},
    {VAProfileH264ConstrainedBaseline, "h264", "constrained_baseline"},
    {VAProfileH264Main, "h264", "main"},
    {VAProfileH264High, "h264", "high"},
#if VA_CHECK_VERSION(1, 18, 0)
    {VAProfileH264High10, "h264", "high10"},
#endif
    {VAProfileVC1Simple, "vc1", "simple"},
    {VAProfileVC1Main, "vc1", "main"},
    {VAProfileVC1Advanced, "vc1", "advanced"},
    {VAProfileVP8Version0_3, "vp8", "0"},
    {VAProfileHEVCMain, "hevc", "main"},
    {VAProfileHEVCMain10, "hevc", "main10"},
    {VAProfileHEVCMain12, "hevc", "main12"},
    {VAProfileHEVCMain422_10, "hevc", "main422_10"},
    {VAProfileHEVCMain422_12, "hevc", "main422_12"},
    {VAProfileHEVCMain444, "hevc", "main444"},
    {VAProfileHEVCMain444_10, "hevc", "main444_10"},
    {VAProfileHEVCMain444_12, "hevc", "main444_12"},
    {VAProfileVP9Profile0, "vp9", "0"},
    {VAProfileVP9Profile1, "vp9", "1"},
    {VAProfileVP9Profile2, "vp9", "2"},
    {VAProfileVP9Profile3, "vp9", "3"},
#if VA_CHECK_VERSION(1, 8, 0)
    {VAProfileAV1Profile0, "av1", "main"},
    {VAProfileAV1Profile1, "av1", "high"},
#endif
};

/* Whether the driver decodes `p` (has its VLD entrypoint). */
static int va_decodes(VADisplay dpy, VAProfile p) {
    int max = vaMaxNumEntrypoints(dpy), n = 0, found = 0;
    VAEntrypoint *eps = max > 0 ? calloc(max, sizeof *eps) : NULL;
    if (eps && vaQueryConfigEntrypoints(dpy, p, eps, &n) == VA_STATUS_SUCCESS)
        for (int i = 0; i < n; i++)
            found |= eps[i] == VAEntrypointVLD;
    free(eps);
    return found;
}
#endif

int tav_va_profiles(const char *device, struct tav_va_profile *out, int n) {
#ifdef TAV_VAAPI
    AVBufferRef *hw = NULL;
    if (av_hwdevice_ctx_create(&hw, AV_HWDEVICE_TYPE_VAAPI, device, NULL, 0) < 0)
        return -1;
    VADisplay dpy = ((AVVAAPIDeviceContext *)((AVHWDeviceContext *)hw->data)->hwctx)->display;
    int max = vaMaxNumProfiles(dpy), have = 0, count = 0;
    VAProfile *profiles = max > 0 ? calloc(max, sizeof *profiles) : NULL;
    if (profiles && vaQueryConfigProfiles(dpy, profiles, &have) != VA_STATUS_SUCCESS)
        have = 0;
    for (size_t i = 0; i < sizeof va_profiles / sizeof *va_profiles && count < n; i++) {
        int listed = 0;
        for (int j = 0; j < have; j++)
            listed |= profiles[j] == va_profiles[i].va;
        if (!listed || !va_decodes(dpy, va_profiles[i].va))
            continue;
        struct tav_va_profile *o = &out[count++];
        memset(o, 0, sizeof *o);
        snprintf(o->codec, sizeof o->codec, "%s", va_profiles[i].codec);
        snprintf(o->profile, sizeof o->profile, "%s", va_profiles[i].profile);
        VAConfigAttrib a[2] = {{.type = VAConfigAttribMaxPictureWidth}, {.type = VAConfigAttribMaxPictureHeight}};
        if (vaGetConfigAttributes(dpy, va_profiles[i].va, VAEntrypointVLD, a, 2) == VA_STATUS_SUCCESS &&
            a[0].value != VA_ATTRIB_NOT_SUPPORTED && a[1].value != VA_ATTRIB_NOT_SUPPORTED) {
            o->max_width = (int)a[0].value;
            o->max_height = (int)a[1].value;
        }
    }
    free(profiles);
    av_buffer_unref(&hw);
    return count;
#else
    (void)device;
    (void)out;
    (void)n;
    return -1;
#endif
}

/* The V4L2 coded formats of a codec (FFmpeg's name): the request API's
 * (stateless, a frame or slice at a time) and the stateful decoders'. */
static const struct {
    const char *codec;
    uint32_t stateless, stateful, stateful2;
} v4l2_formats[] = {
    {"h264", v4l2_fourcc('S', '2', '6', '4'), v4l2_fourcc('H', '2', '6', '4'), 0},
    {"hevc", v4l2_fourcc('S', '2', '6', '5'), v4l2_fourcc('H', 'E', 'V', 'C'), 0},
    {"vp8", v4l2_fourcc('V', 'P', '8', 'F'), v4l2_fourcc('V', 'P', '8', '0'), 0},
    {"vp9", v4l2_fourcc('V', 'P', '9', 'F'), v4l2_fourcc('V', 'P', '9', '0'), 0},
    {"av1", v4l2_fourcc('A', 'V', '1', 'F'), 0, 0},
    {"mpeg2video", v4l2_fourcc('M', 'G', '2', 'S'), v4l2_fourcc('M', 'P', 'G', '2'), 0},
    {"mpeg1video", 0, v4l2_fourcc('M', 'P', 'G', '1'), 0},
    {"mpeg4", 0, v4l2_fourcc('M', 'P', 'G', '4'), 0},
    {"h263", 0, v4l2_fourcc('H', '2', '6', '3'), 0},
    {"vc1", 0, v4l2_fourcc('V', 'C', '1', 'G'), v4l2_fourcc('V', 'C', '1', 'L')},
};

/* The largest coded picture of `fmt` the device on `fd` says it takes, on
 * its output queue (where coded data goes in). */
static void v4l2_max_size(int fd, uint32_t fmt, int *w, int *h) {
    struct v4l2_frmsizeenum s = {.pixel_format = fmt};
    for (s.index = 0; ioctl(fd, VIDIOC_ENUM_FRAMESIZES, &s) == 0; s.index++) {
        if (s.type == V4L2_FRMSIZE_TYPE_DISCRETE) {
            if ((int)s.discrete.width > *w)
                *w = (int)s.discrete.width;
            if ((int)s.discrete.height > *h)
                *h = (int)s.discrete.height;
            continue;
        }
        if ((int)s.stepwise.max_width > *w)
            *w = (int)s.stepwise.max_width;
        if ((int)s.stepwise.max_height > *h)
            *h = (int)s.stepwise.max_height;
        break;
    }
}

/* Whether the device on `fd` is a memory-to-memory one taking `fmt` in. */
static int v4l2_takes(int fd, uint32_t fmt) {
    struct v4l2_capability cap = {0};
    if (ioctl(fd, VIDIOC_QUERYCAP, &cap) < 0)
        return 0;
    uint32_t caps = cap.capabilities & V4L2_CAP_DEVICE_CAPS ? cap.device_caps : cap.capabilities;
    enum v4l2_buf_type type;
    if (caps & V4L2_CAP_VIDEO_M2M_MPLANE)
        type = V4L2_BUF_TYPE_VIDEO_OUTPUT_MPLANE;
    else if (caps & V4L2_CAP_VIDEO_M2M)
        type = V4L2_BUF_TYPE_VIDEO_OUTPUT;
    else
        return 0;
    struct v4l2_fmtdesc d = {.type = type};
    for (d.index = 0; ioctl(fd, VIDIOC_ENUM_FMT, &d) == 0; d.index++)
        if (d.pixelformat == fmt)
            return 1;
    return 0;
}

int tav_v4l2_decodes(const char *codec, int stateless, int *max_w, int *max_h) {
    *max_w = *max_h = 0;
    uint32_t fmts[2] = {0, 0};
    for (size_t i = 0; i < sizeof v4l2_formats / sizeof *v4l2_formats; i++)
        if (!strcmp(v4l2_formats[i].codec, codec)) {
            fmts[0] = stateless ? v4l2_formats[i].stateless : v4l2_formats[i].stateful;
            fmts[1] = stateless ? 0 : v4l2_formats[i].stateful2;
        }
    if (!fmts[0])
        return 0;
    DIR *dir = opendir("/dev");
    if (!dir)
        return 0;
    int found = 0;
    struct dirent *e;
    while ((e = readdir(dir))) {
        if (strncmp(e->d_name, "video", 5))
            continue;
        char path[300];
        snprintf(path, sizeof path, "/dev/%s", e->d_name);
        int fd = open(path, O_RDWR | O_NONBLOCK | O_CLOEXEC);
        if (fd < 0)
            continue;
        for (int f = 0; f < 2 && fmts[f]; f++)
            if (v4l2_takes(fd, fmts[f])) {
                found = 1;
                v4l2_max_size(fd, fmts[f], max_w, max_h);
            }
        close(fd);
    }
    closedir(dir);
    return found;
}

/* The video stream `st` opened on the V4L2 M2M decoder the options give
 * its codec to (decision 0053), its frames DRM-PRIME in linear NV12, as
 * VA-API's: display planes and the shell's shader take them. <0 if it
 * can't be (no such decoder in FFmpeg, no device that takes the codec):
 * the caller goes on as without it. */
static int open_m2m(struct tav *t, AVStream *st, const struct tav_open_opts *o, AVCodecContext **out) {
    const AVCodecParameters *p = st->codecpar;
    const char *fmt = p->format != AV_PIX_FMT_NONE ? av_get_pix_fmt_name(p->format) : NULL;
    const char *name = avcodec_get_name(p->codec_id);
    /* Every way this falls back to the other decoders is logged: the
     * information panel only shows which decoder won. */
    if (!o || !o->n_m2m)
        return AVERROR(ENOTSUP); /* no board's list: most boards */
    if (!tav_m2m_takes(o->m2m, o->n_m2m, name, p->width, p->height, fmt ? fmt : "")) {
        av_log(NULL, AV_LOG_INFO, "tav: V4L2 M2M: not for %s %dx%d %s (video-decoders.toml)\n",
               name, p->width, p->height, fmt ? fmt : "(format unknown)");
        return AVERROR(ENOTSUP);
    }
    const AVCodec *codec = m2m_decoder(p->codec_id);
    if (!codec) {
        av_log(NULL, AV_LOG_WARNING, "tav: V4L2 M2M: FFmpeg has no %s_v4l2m2m decoder (built without it?)\n", name);
        return AVERROR_DECODER_NOT_FOUND;
    }
    AVCodecContext *c = avcodec_alloc_context3(codec);
    if (!c)
        return AVERROR(ENOMEM);
    AVDictionary *opts = NULL;
    int r = avcodec_parameters_to_context(c, p);
    if (r < 0)
        goto fail;
    c->pkt_timebase = st->time_base;
    c->opaque = t;
    t->be = &m2m_backend;
    c->get_format = get_hw_format;
    /* As for the GPU's decoders (open_decoder): room for the last frame and
     * those a display plane holds. Raspberry Pi's FFmpeg adds these to its
     * capture queue (32 buffers at most). */
    c->extra_hw_frames = 2 + 8;
    /* Linear NV12, of the formats the decoder offers (Raspberry Pi's
     * FFmpeg option): what vc4's planes scan out and the shader imports. */
    av_dict_set(&opts, "pixel_format", "nv12", 0);
    t->hw_active = 1;
    r = avcodec_open2(c, codec, &opts);
    av_dict_free(&opts);
    if (r < 0)
        goto fail;
    av_log(NULL, AV_LOG_INFO, "tav: V4L2 M2M: %s %dx%d on %s\n", name, p->width, p->height, codec->name);
    *out = c;
    return 0;
fail:
    av_log(NULL, AV_LOG_WARNING, "tav: V4L2 M2M: %s didn't open (%s); the other decoders take %s\n",
           codec->name, av_err2str(r), name);
    av_dict_free(&opts);
    avcodec_free_context(&c);
    t->be = NULL;
    t->hw_active = 0;
    return r;
}

/* `codec` opened for the stream `st`, a video one on the device in use. */
static int open_codec(struct tav *t, AVStream *st, const AVCodec *codec, AVCodecContext **out) {
    AVCodecContext *c = avcodec_alloc_context3(codec);
    if (!c)
        return AVERROR(ENOMEM);
    int r = avcodec_parameters_to_context(c, st->codecpar);
    if (r < 0)
        goto fail;
    c->pkt_timebase = st->time_base;
    c->opaque = t;
    if (st->codecpar->codec_type == AVMEDIA_TYPE_VIDEO) {
        c->thread_count = 0; /* as many as there are cores */
        if (t->be) {
            c->hw_device_ctx = av_buffer_ref(t->hw);
            c->get_format = get_hw_format;
            /* Room in the surface pool for the last frame (vlast) and for
             * the frames a display plane holds (TAV_MAX_HELD at most, the
             * player's ring uses fewer) while the next ones decode. */
            c->extra_hw_frames = 2 + 8;
            /* A software-only decoder (dav1d) never asks get_hw_format. */
            t->hw_active = may_decode_on(codec, t->be->device);
        }
    }
    r = avcodec_open2(c, codec, NULL);
    if (r < 0)
        goto fail;
    *out = c;
    return 0;
fail:
    avcodec_free_context(&c);
    return r;
}

/* The GPU can't decode this video (a profile or a size it lacks, or none
 * of the codec at all): the CPU's decoder from here on. The GPU says so on
 * a keyframe, whose packet is then sent again. */
static int video_on_cpu(struct tav *t) {
    const AVCodec *codec = t->cpu_codec;
    AVCodecContext *c = NULL;
    t->cpu_codec = NULL;
    t->to_cpu = 0;
    int r = open_codec(t, t->fmt->streams[t->vi], codec, &c);
    if (r < 0)
        return r;
    av_log(NULL, AV_LOG_INFO, "tav: the GPU doesn't take this %s video: %s decodes it\n",
           avcodec_get_name(codec->id), codec->name);
    c->skip_frame = t->vdec->skip_frame;
    avcodec_free_context(&t->vdec);
    t->vdec = c;
    t->hw_active = 0;
    t->verr_run = 0;
    return 0;
}

static int open_decoder(struct tav *t, int idx, AVCodecContext **out, int hwaccel, const struct tav_open_opts *o) {
    AVStream *st = t->fmt->streams[idx];
    const char *hw_device = o ? o->hw_device : NULL;
    if (hwaccel && st->codecpar->codec_type == AVMEDIA_TYPE_VIDEO && open_m2m(t, st, o, out) == 0)
        return 0;
    const AVCodec *codec = avcodec_find_decoder(st->codecpar->codec_id);
    if (!codec)
        return AVERROR_DECODER_NOT_FOUND;
    if (st->codecpar->codec_type == AVMEDIA_TYPE_VIDEO) {
        for (size_t b = 0; hwaccel && !t->be && b < sizeof backends / sizeof *backends; b++)
            if (av_hwdevice_ctx_create(&t->hw, backends[b]->device, hw_device, NULL, 0) == 0)
                t->be = backends[b];
        /* The CPU must not decode it: a decoder that uses the device, or
         * none, said at once. */
        if (t->no_sw && (!t->be || !(codec = decoder_on(codec, t->be->device))))
            return TAV_ENOSOFTWARE;
        /* The GPU first, as for the codecs whose default decoder uses it;
         * the default one if the GPU turns the video down (decision 0063). */
        const AVCodec *gpu = !t->no_sw && t->be ? decoder_on(codec, t->be->device) : NULL;
        if (gpu && gpu != codec) {
            t->cpu_codec = codec;
            codec = gpu;
        }
    }
    int r = open_codec(t, st, codec, out);
    if (r < 0 && t->cpu_codec && st->codecpar->codec_type == AVMEDIA_TYPE_VIDEO) {
        codec = t->cpu_codec;
        t->cpu_codec = NULL;
        t->to_cpu = 0;
        r = open_codec(t, st, codec, out);
    }
    return r;
}

int tav_next(tav *t, int64_t *pts_us);
int tav_seek(tav *t, int64_t us);
static void after_seek(tav *t, int64_t us);

/* HDR video whose container carries no mastering metadata (it is in the
 * HEVC SEI): decode the first frame for it, then go back to the start. */
static void probe_hdr_metadata(tav *t) {
    /* Seeking after the probe discards buffered packets even when the
     * seek fails. A pipe cannot supply those references a second time. */
    if (!t->fmt->pb || !(t->fmt->pb->seekable & AVIO_SEEKABLE_NORMAL))
        return;
    if (t->vi < 0)
        return;
    const AVCodecParameters *p = t->fmt->streams[t->vi]->codecpar;
    if (p->color_trc != AVCOL_TRC_SMPTE2084 ||
        av_packet_side_data_get(p->coded_side_data, p->nb_coded_side_data, AV_PKT_DATA_MASTERING_DISPLAY_METADATA))
        return;
    int64_t pts;
    for (int i = 0; i < 1000; i++) {
        int r = tav_next(t, &pts);
        if (r <= 0)
            break;
        if (r != TAV_VIDEO)
            continue;
        const AVFrameSideData *sd = av_frame_get_side_data(t->vlast, AV_FRAME_DATA_MASTERING_DISPLAY_METADATA);
        if (sd) {
            t->first_md = *(const AVMasteringDisplayMetadata *)sd->data;
            t->has_first_md = 1;
        }
        sd = av_frame_get_side_data(t->vlast, AV_FRAME_DATA_CONTENT_LIGHT_LEVEL);
        if (sd) {
            t->first_cll = *(const AVContentLightMetadata *)sd->data;
            t->has_first_cll = 1;
        }
        break;
    }
    tav_seek(t, 0); /* the start (times are from it) */
    t->frames_decoded = t->gpu_frames = 0;
    t->vpts_us = t->apts_us = AV_NOPTS_VALUE;
}

/* ---- A title that isn't a file: bytes from the caller (tav_io). -------- */

static int io_read(void *opaque, uint8_t *buf, int len) {
    const struct tav_io *io = opaque;
    int n = io->read(io->opaque, buf, len);
    return n > 0 ? n : n == 0 ? AVERROR_EOF : AVERROR(EIO);
}

static int64_t io_seek(void *opaque, int64_t pos, int whence) {
    const struct tav_io *io = opaque;
    _Static_assert(TAV_SEEK_SIZE == AVSEEK_SIZE, "AVSEEK_SIZE");
    int64_t r = io->seek(io->opaque, pos, whence & ~AVSEEK_FORCE);
    return r >= 0 ? r : AVERROR(EINVAL);
}

#define IO_BUFFER (64 << 10)

/* A format context reading through `io`, which must outlive it. */
static int io_alloc(const struct tav_io *io, AVFormatContext **fmt, AVIOContext **pb) {
    uint8_t *buf = av_malloc(IO_BUFFER);
    *pb = buf ? avio_alloc_context(buf, IO_BUFFER, 0, (void *)io, io_read, NULL, io->seek ? io_seek : NULL) : NULL;
    *fmt = *pb ? avformat_alloc_context() : NULL;
    if (!*fmt) {
        if (!*pb)
            av_free(buf);
        return AVERROR(ENOMEM);
    }
    (*fmt)->pb = *pb;
    (*fmt)->flags |= AVFMT_FLAG_CUSTOM_IO;
    /* What a server sends must never make a demuxer open something else
     * (a playlist naming local files). */
    (*fmt)->protocol_whitelist = av_strdup("none");
    return (*fmt)->protocol_whitelist ? 0 : AVERROR(ENOMEM);
}

static void io_free(AVIOContext **pb) {
    if (!*pb)
        return;
    av_freep(&(*pb)->buffer);
    avio_context_free(pb);
}

static int io_open(struct tav *t, const struct tav_io *io) {
    t->io = *io;
    return io_alloc(&t->io, &t->fmt, &t->pb);
}

static void io_close(struct tav *t) {
    io_free(&t->pb);
}

tav *tav_open(const char *url, const struct tav_io *io, int hwaccel, char *err, int errlen) {
    struct tav_open_opts o = {.hwaccel = hwaccel};
    return tav_open_ex(url, io, &o, err, errlen);
}

tav *tav_open_ex(const char *url, const struct tav_io *io, const struct tav_open_opts *o, char *err, int errlen) {
    int hwaccel = o->hwaccel;
    struct tav *t = calloc(1, sizeof *t);
    if (!t) {
        err_str(AVERROR(ENOMEM), err, errlen);
        return NULL;
    }
    t->vi = t->ai = t->si = -1;
    t->plane_fd = -1;
    for (int i = 0; i < TAV_MAX_HELD; i++)
        t->sw_bufs[i].idx = -1;
    if (o->plane_card && *o->plane_card)
        snprintf(t->plane_card, sizeof t->plane_card, "%s", o->plane_card);
    if (o->plane_formats && o->n_plane_formats > 0) {
        int n = o->n_plane_formats;
        if (n > (int)(sizeof t->plane_formats / sizeof t->plane_formats[0]))
            n = (int)(sizeof t->plane_formats / sizeof t->plane_formats[0]);
        memcpy(t->plane_formats, o->plane_formats, (size_t)n * sizeof t->plane_formats[0]);
        t->n_plane_formats = n;
    }
    t->skip_until = AV_NOPTS_VALUE;
    /* The stream whose decoder couldn't be opened: named in the error. */
    int failed = -1;
    int r = io ? io_open(t, io) : 0;
    if (r < 0)
        goto fail;
    const AVInputFormat *ifmt = NULL;
    if (o->format && *o->format && !(ifmt = av_find_input_format(o->format))) {
        r = AVERROR_DEMUXER_NOT_FOUND;
        goto fail;
    }
    AVDictionary *dict = NULL;
    if (o->fps_num > 0 && o->fps_den > 0) {
        /* Raw video has no timestamps: its frame rate gives them. */
        char fr[32];
        snprintf(fr, sizeof fr, "%d/%d", o->fps_num, o->fps_den);
        av_dict_set(&dict, "framerate", fr, 0);
    }
    if (o->probe_bytes > 0)
        av_dict_set_int(&dict, "probesize", o->probe_bytes, 0);
    /* A path must not lead the demuxer elsewhere (a playlist naming URLs or
     * other files' protocols): only what the caller allows. */
    if (!io && o->protocols && *o->protocols)
        av_dict_set(&dict, "protocol_whitelist", o->protocols, 0);
    r = avformat_open_input(&t->fmt, io ? NULL : url, ifmt, &dict);
    av_dict_free(&dict);
    if (r < 0)
        goto fail;
    r = avformat_find_stream_info(t->fmt, NULL);
    if (r < 0)
        goto fail;
    t->start_us = t->fmt->start_time != AV_NOPTS_VALUE ? t->fmt->start_time : 0;
    t->vi = av_find_best_stream(t->fmt, AVMEDIA_TYPE_VIDEO, -1, -1, NULL, 0);
    t->ai = av_find_best_stream(t->fmt, AVMEDIA_TYPE_AUDIO, -1, -1, NULL, 0);
    /* What the caller knows beats a guess (IVF only has a time base). */
    if (t->vi >= 0 && o->fps_num > 0 && o->fps_den > 0)
        t->fmt->streams[t->vi]->avg_frame_rate = (AVRational){o->fps_num, o->fps_den};
    if (t->vi < 0)
        t->vi = -1;
    if (t->ai < 0)
        t->ai = -1;
    /* Cover art is a "video" stream of one picture: not video. */
    if (t->vi >= 0 && (t->fmt->streams[t->vi]->disposition & AV_DISPOSITION_ATTACHED_PIC))
        t->vi = -1;
    /* Taken from another source, or not wanted. */
    if (o->no_video)
        t->vi = -1;
    if (o->no_audio)
        t->ai = -1;
    if (t->vi < 0 && t->ai < 0) {
        r = AVERROR_STREAM_NOT_FOUND;
        goto fail;
    }
    if (t->vi >= 0 && (t->fmt->iformat->flags & AVFMT_NOTIMESTAMPS)) {
        t->synth = 1;
        t->synth_fps = av_guess_frame_rate(t->fmt, t->fmt->streams[t->vi], NULL);
        if (t->synth_fps.num <= 0 || t->synth_fps.den <= 0)
            t->synth_fps = (AVRational){25, 1};
    }
    if (t->vi >= 0)
        t->no_sw = software_refused(o, avcodec_get_name(t->fmt->streams[t->vi]->codecpar->codec_id));
    if (t->vi >= 0 && (r = open_decoder(t, t->vi, &t->vdec, hwaccel, o)) < 0) {
        failed = t->vi;
        goto fail;
    }
    if (t->ai >= 0 && (r = open_decoder(t, t->ai, &t->adec, 0, NULL)) < 0) {
        failed = t->ai;
        goto fail;
    }
    for (unsigned i = 0; i < t->fmt->nb_streams; i++)
        if ((int)i != t->vi && (int)i != t->ai)
            t->fmt->streams[i]->discard = AVDISCARD_ALL;
    t->pkt = av_packet_alloc();
    t->frame = av_frame_alloc();
    t->sw = av_frame_alloc();
    t->vlast = av_frame_alloc();
    if (!t->pkt || !t->frame || !t->sw || !t->vlast) {
        r = AVERROR(ENOMEM);
        goto fail;
    }
    t->vpts_us = t->apts_us = AV_NOPTS_VALUE;
    t->last_format = t->last_sw_format = AV_PIX_FMT_NONE;
    if (t->be)
        t->be->describe(t, t->hw_driver, sizeof t->hw_driver);
    probe_hdr_metadata(t);
    /* Its first frame, decoded for the metadata, came to the CPU. */
    if (t->sw_refused) {
        r = TAV_ENOSOFTWARE;
        failed = t->vi;
        goto fail;
    }
    return t;
fail:
    if (r == AVERROR_DECODER_NOT_FOUND && failed >= 0 && err && errlen > 0) {
        /* "no audio decoder for dts": what can't be played, not just why. */
        const AVCodecParameters *p = t->fmt->streams[failed]->codecpar;
        snprintf(err, errlen, "no %s decoder for %s", av_get_media_type_string(p->codec_type),
                 p->codec_id == AV_CODEC_ID_NONE ? "an unknown codec" : avcodec_get_name(p->codec_id));
    } else if (r == TAV_ENOSOFTWARE && failed >= 0 && err && errlen > 0) {
        /* Read by matte-av (software_refused): keep the words. */
        snprintf(err, errlen, "software video decoding is off for %s",
                 avcodec_get_name(t->fmt->streams[failed]->codecpar->codec_id));
    } else {
        err_str(r, err, errlen);
    }
    tav_close(t);
    return NULL;
}

static void bsubs_clear(tav *t) {
    for (int i = 0; i < t->nbsubs; i++)
        avsubtitle_free(&t->bsubs[i].sub);
    t->nbsubs = 0;
}

/* Stop showing subtitles. */
static void sub_off(tav *t) {
    if (t->si >= 0 && t->si < (int)t->fmt->nb_streams)
        t->fmt->streams[t->si]->discard = AVDISCARD_ALL;
    avcodec_free_context(&t->sdec);
    bsubs_clear(t);
    if (t->asst)
        ass_free_track(t->asst);
    t->asst = NULL;
    t->ass_imgs = NULL;
    t->ass_sig++;
    t->si = -1;
    t->sbitmap = 0;
}

/* ------------------------------------------------------ passthrough ---- */

static void pt_close(tav *t) {
    if (!t->spdif)
        return;
    if (t->spdif->pb) {
        av_freep(&t->spdif->pb->buffer);
        avio_context_free(&t->spdif->pb);
    }
    avformat_free_context(t->spdif);
    t->spdif = NULL;
    t->iec_len = 0;
    t->iec_pts_pending = 1;
}

#if defined(FF_API_AVIO_WRITE_NONCONST) && FF_API_AVIO_WRITE_NONCONST
static int iec_write(void *opaque, uint8_t *buf, int size) {
#else
static int iec_write(void *opaque, const uint8_t *buf, int size) {
#endif
    tav *t = opaque;
    if (t->iec_len + (size_t)size > t->iec_cap) {
        size_t cap = (t->iec_len + (size_t)size) * 2;
        uint8_t *n = av_realloc(t->iec, cap);
        if (!n)
            return AVERROR(ENOMEM);
        t->iec = n;
        t->iec_cap = cap;
    }
    memcpy(t->iec + t->iec_len, buf, (size_t)size);
    t->iec_len += (size_t)size;
    return size;
}

/* A new IEC 61937 muxer for the audio track, in mode `t->pt_mode`. */
static int pt_open(tav *t) {
    pt_close(t);
    const AVStream *in = t->fmt->streams[t->ai];
    const AVOutputFormat *of = av_guess_format("spdif", NULL, NULL);
    if (!of)
        return AVERROR_MUXER_NOT_FOUND;
    AVFormatContext *m = NULL;
    int r = avformat_alloc_output_context2(&m, of, NULL, NULL);
    if (r < 0)
        return r;
    AVStream *st = avformat_new_stream(m, NULL);
    uint8_t *buf = av_malloc(4096);
    if (!st || !buf || (r = avcodec_parameters_copy(st->codecpar, in->codecpar)) < 0) {
        av_free(buf);
        avformat_free_context(m);
        return r < 0 ? r : AVERROR(ENOMEM);
    }
    st->time_base = in->time_base;
    m->pb = avio_alloc_context(buf, 4096, 1, t, NULL, iec_write, NULL);
    if (!m->pb) {
        av_free(buf);
        avformat_free_context(m);
        return AVERROR(ENOMEM);
    }
    t->spdif = m;
    AVDictionary *o = NULL;
    /* DTS-HD MA whole (high bit rate); plain DTS: the core only. */
    if (!strcmp(t->pt_mode, "dtshd-ma"))
        av_dict_set(&o, "dtshd_rate", "768000", 0);
    r = avformat_write_header(m, &o);
    av_dict_free(&o);
    if (r < 0) {
        pt_close(t);
        return r;
    }
    t->iec_len = 0;
    t->iec_pts_pending = 1;
    t->iec_seq = 0;
    return 0;
}

int tav_set_passthrough(tav *t, const char *mode, int *rate, int *channels) {
    pt_close(t);
    t->pt_mode[0] = 0;
    if (!mode || !*mode || t->ai < 0)
        return 0;
    const AVCodecParameters *p = t->fmt->streams[t->ai]->codecpar;
    int sr = p->sample_rate > 0 ? p->sample_rate : 48000;
    /* What the bursts travel as (IEC 61937): 16-bit stereo at the codec's
     * rate (AC-3, DTS core) or four times it (E-AC-3); high bit rate
     * formats as 8 channels at 192 kHz (176.4 for the 44.1 kHz family). */
    int ok = 1;
    switch (p->codec_id) {
    case AV_CODEC_ID_AC3:
        ok = !strcmp(mode, "ac3");
        *rate = sr, *channels = 2;
        break;
    case AV_CODEC_ID_EAC3:
        ok = !strcmp(mode, "eac3");
        *rate = sr * 4, *channels = 2;
        break;
    case AV_CODEC_ID_DTS:
        ok = !strcmp(mode, "dts") || !strcmp(mode, "dtshd-ma");
        if (!strcmp(mode, "dtshd-ma"))
            *rate = 192000, *channels = 8;
        else
            *rate = sr, *channels = 2;
        break;
    case AV_CODEC_ID_TRUEHD:
        ok = !strcmp(mode, "truehd");
        *rate = sr % 44100 == 0 ? 176400 : 192000, *channels = 8;
        break;
    default:
        ok = 0;
    }
    if (!ok)
        return AVERROR(EINVAL);
    snprintf(t->pt_mode, sizeof t->pt_mode, "%s", mode);
    int r = pt_open(t);
    if (r < 0) {
        t->pt_mode[0] = 0;
        return r;
    }
    t->pt_rate = *rate;
    t->pt_ch = *channels;
    return 0;
}

static int64_t to_us(tav *t, int idx, int64_t ts);

/* One audio packet into the muxer. */
static void pt_write(tav *t, AVPacket *pkt) {
    /* The burst starts with the first packet written since the last one
     * was taken: its time, not that of the packets the muxer holds with it. */
    if (t->iec_pts_pending) {
        int64_t ts = pkt->pts != AV_NOPTS_VALUE ? pkt->pts : pkt->dts;
        t->iec_pts = to_us(t, t->ai, ts);
        t->iec_pts_pending = 0;
    }
    AVPacket *p = av_packet_clone(pkt);
    if (!p)
        return;
    p->stream_index = 0;
    /* The muxer only checks that timestamps increase, and drops packets
     * whose don't: Matroska's are rounded to the millisecond, so TrueHD's
     * 0.83 ms units often share one. A count instead. */
    p->pts = p->dts = t->iec_seq++;
    p->duration = 0;
    /* A broken frame is skipped (the receiver mutes for it). */
    av_write_frame(t->spdif, p);
    av_packet_free(&p);
    /* Whatever burst came out, whole, into `iec` now. */
    avio_flush(t->spdif->pb);
}

/* A surface's fds, each closed once (planes may share one). */
static void surface_close(tav_surface *s) {
    for (int p = 0; p < 4; p++) {
        if (s->fd[p] < 0)
            continue;
        int dup = 0;
        for (int q = 0; q < p; q++)
            dup |= s->fd[q] == s->fd[p];
        if (!dup)
            close(s->fd[p]);
    }
}

static int xioctl(int fd, unsigned long req, void *arg) {
    int r;
    do {
        r = ioctl(fd, req, arg);
    } while (r < 0 && errno == EINTR);
    return r;
}

static void sw_pool_clear(tav *t) {
    for (int i = 0; i < TAV_MAX_HELD; i++) {
        if (t->sw_bufs[i].map)
            munmap(t->sw_bufs[i].map, t->sw_bufs[i].map_size);
        if (t->sw_bufs[i].handle && t->plane_fd >= 0) {
            struct drm_mode_destroy_dumb d = {.handle = t->sw_bufs[i].handle};
            xioctl(t->plane_fd, DRM_IOCTL_MODE_DESTROY_DUMB, &d);
        }
        t->sw_bufs[i].idx = -1;
        t->sw_bufs[i].handle = 0;
        t->sw_bufs[i].map = NULL;
        t->sw_bufs[i].map_size = 0;
    }
    t->sw_w = t->sw_h = 0;
    t->sw_fourcc = 0;
}

static void gsurf_clear(tav *t) {
    sw_pool_clear(t);
    for (int i = 0; i < t->ngsurf; i++)
        surface_close(&t->gsurf[i]);
    t->ngsurf = 0;
    av_buffer_unref(&t->gpool);
    t->ggen++;
}

void tav_plane_release(tav *t) {
    for (int i = 0; i < TAV_MAX_HELD; i++)
        av_frame_free(&t->held[i]);
}

static void ext_free(struct ext_sub *x) {
    for (int e = 0; e < x->nev; e++)
        free(x->ev[e].line);
    free(x->ev);
    free(x->header);
    x->ev = NULL;
    x->nev = 0;
    x->header = NULL;
    x->header_size = 0;
}

void tav_close(tav *t) {
    if (!t)
        return;
    tav_plane_release(t);
    gsurf_clear(t);
    if (t->plane_fd >= 0) {
        close(t->plane_fd);
        t->plane_fd = -1;
    }
    hw_release(t);
    if (t->fmt)
        sub_off(t);
    if (t->assr)
        ass_renderer_done(t->assr);
    if (t->ass)
        ass_library_done(t->ass);
    for (int i = 0; i < t->next; i++)
        ext_free(&t->ext[i]);
    free(t->ext);
    avcodec_free_context(&t->vdec);
    avcodec_free_context(&t->adec);
    av_buffer_unref(&t->hw);
    avformat_close_input(&t->fmt);
    io_close(t);
    av_packet_free(&t->pkt);
    av_frame_free(&t->frame);
    av_frame_free(&t->sw);
    av_frame_free(&t->vlast);
    sws_freeContext(t->sws);
    pt_close(t);
    av_free(t->iec);
    tone_free(t->tm);
    av_free(t->hdr_buf);
    swr_free(&t->swr);
    av_free(t->abuf);
    free(t);
}

static void each_tag(const AVDictionary *d, void (*cb)(void *, const char *, const char *), void *opaque) {
    const AVDictionaryEntry *e = NULL;
    while ((e = av_dict_get(d, "", e, AV_DICT_IGNORE_SUFFIX)))
        cb(opaque, e->key, e->value);
}

void tav_tags(tav *t, void (*cb)(void *opaque, const char *key, const char *value), void *opaque) {
    each_tag(t->fmt->metadata, cb, opaque);
    if (t->ai >= 0)
        each_tag(t->fmt->streams[t->ai]->metadata, cb, opaque);
}

int tav_cover(tav *t, const uint8_t **data) {
    const AVPacket *best = NULL;
    for (unsigned i = 0; i < t->fmt->nb_streams; i++) {
        AVStream *st = t->fmt->streams[i];
        if (!(st->disposition & AV_DISPOSITION_ATTACHED_PIC) || st->attached_pic.size <= 0)
            continue;
        /* FFmpeg keeps the picture's role as the stream's comment. */
        AVDictionaryEntry *role = av_dict_get(st->metadata, "comment", NULL, 0);
        int front = role && !strcmp(role->value, "Cover (front)");
        if (!best || front)
            best = &st->attached_pic;
        if (front)
            break;
    }
    if (!best)
        return 0;
    *data = best->data;
    return best->size;
}

/* A video's frame rate, 0/1 when nothing says it. FFmpeg then gives the
 * time base's rate: 1000000 for a stream timed in microseconds. */
static AVRational frame_rate(const AVStream *st) {
    AVRational r = st->avg_frame_rate.num ? st->avg_frame_rate : st->r_frame_rate;
    if (r.num <= 0 || r.den <= 0 || av_q2d(r) > 1000)
        return (AVRational){0, 1};
    return r;
}

void tav_info(tav *t, struct tav_info *i) {
    memset(i, 0, sizeof *i);
    i->duration_us = t->fmt->duration > 0 ? t->fmt->duration : 0;
    i->hw = t->hw_active;
    if (t->vi >= 0) {
        AVStream *st = t->fmt->streams[t->vi];
        AVRational r = frame_rate(st);
        i->width = st->codecpar->width;
        i->height = st->codecpar->height;
        i->fps_num = r.num;
        i->fps_den = r.den;
        i->transfer = st->codecpar->color_trc == AVCOL_TRC_SMPTE2084 ? 1
                    : st->codecpar->color_trc == AVCOL_TRC_ARIB_STD_B67 ? 2 : 0;
        snprintf(i->video_codec, sizeof i->video_codec, "%s", avcodec_get_name(st->codecpar->codec_id));
    }
    if (t->ai >= 0) {
        AVStream *st = t->fmt->streams[t->ai];
        i->audio_channels = st->codecpar->ch_layout.nb_channels;
        i->audio_rate = st->codecpar->sample_rate;
        snprintf(i->audio_codec, sizeof i->audio_codec, "%s", avcodec_get_name(st->codecpar->codec_id));
        AVDictionaryEntry *lang = av_dict_get(st->metadata, "language", NULL, 0);
        if (lang)
            snprintf(i->audio_lang, sizeof i->audio_lang, "%s", lang->value);
    }
    AVDictionaryEntry *title = av_dict_get(t->fmt->metadata, "title", NULL, 0);
    if (title)
        snprintf(i->title, sizeof i->title, "%s", title->value);

    snprintf(i->container, sizeof i->container, "%s",
             t->fmt->iformat->long_name ? t->fmt->iformat->long_name : t->fmt->iformat->name);
    i->bitrate = t->fmt->bit_rate;
    for (unsigned s = 0; s < t->fmt->nb_streams; s++) {
        enum AVMediaType type = t->fmt->streams[s]->codecpar->codec_type;
        i->audio_tracks += type == AVMEDIA_TYPE_AUDIO;
        i->subtitle_tracks += type == AVMEDIA_TYPE_SUBTITLE;
    }
    if (t->vi >= 0) {
        AVCodecParameters *p = t->fmt->streams[t->vi]->codecpar;
        const char *prof = avcodec_profile_name(p->codec_id, p->profile);
        snprintf(i->video_profile, sizeof i->video_profile, "%s", prof ? prof : "");
        const AVPixFmtDescriptor *d = av_pix_fmt_desc_get(p->format);
        snprintf(i->pixel_format, sizeof i->pixel_format, "%s", d ? d->name : "");
        i->bit_depth = d ? d->comp[0].depth : 0;
        const char *n = av_color_primaries_name(p->color_primaries);
        snprintf(i->primaries, sizeof i->primaries, "%s", n && p->color_primaries != AVCOL_PRI_UNSPECIFIED ? n : "");
        n = av_color_transfer_name(p->color_trc);
        snprintf(i->transfer_name, sizeof i->transfer_name, "%s", n && p->color_trc != AVCOL_TRC_UNSPECIFIED ? n : "");
        snprintf(i->range, sizeof i->range, "%s", p->color_range == AVCOL_RANGE_JPEG ? "full" : p->color_range == AVCOL_RANGE_MPEG ? "limited" : "");
        i->video_bitrate = p->bit_rate;
        i->decode_threads = t->vdec ? t->vdec->thread_count : 0;
        i->hw = t->hw_active && (t->frames_decoded == 0 || (t->be && t->last_format == t->be->format));
        snprintf(i->hw_driver, sizeof i->hw_driver, "%s", i->hw ? t->hw_driver : "");
        n = t->last_format != AV_PIX_FMT_NONE ? av_get_pix_fmt_name(t->last_format) : NULL;
        snprintf(i->frame_format, sizeof i->frame_format, "%s", n ? n : "");
        n = t->last_sw_format != AV_PIX_FMT_NONE ? av_get_pix_fmt_name(t->last_sw_format) : NULL;
        snprintf(i->frame_sw_format, sizeof i->frame_sw_format, "%s", n ? n : "");
        i->frames_decoded = t->frames_decoded;
        snprintf(i->tone_map, sizeof i->tone_map, "%s", t->tone_desc);
        const AVPacketSideData *sd =
            av_packet_side_data_get(p->coded_side_data, p->nb_coded_side_data, AV_PKT_DATA_MASTERING_DISPLAY_METADATA);
        const AVMasteringDisplayMetadata *m = sd ? (const void *)sd->data : t->has_first_md ? &t->first_md : NULL;
        if (m) {
            if (m->has_primaries) {
                for (int c = 0; c < 3; c++) {
                    i->mastering_xy[c * 2] = av_q2d(m->display_primaries[c][0]);
                    i->mastering_xy[c * 2 + 1] = av_q2d(m->display_primaries[c][1]);
                }
                i->mastering_xy[6] = av_q2d(m->white_point[0]);
                i->mastering_xy[7] = av_q2d(m->white_point[1]);
            }
            if (m->has_luminance) {
                i->mastering_max = av_q2d(m->max_luminance);
                i->mastering_min = av_q2d(m->min_luminance);
            }
        }
        sd = av_packet_side_data_get(p->coded_side_data, p->nb_coded_side_data, AV_PKT_DATA_CONTENT_LIGHT_LEVEL);
        const AVContentLightMetadata *cll = sd ? (const void *)sd->data : t->has_first_cll ? &t->first_cll : NULL;
        if (cll) {
            i->max_cll = (int)cll->MaxCLL;
            i->max_fall = (int)cll->MaxFALL;
        }
        i->gpu_frames = t->gpu_frames;
    }
    i->decode_errors = t->decode_errors;
    if (t->ai >= 0) {
        AVCodecParameters *p = t->fmt->streams[t->ai]->codecpar;
        const char *prof = avcodec_profile_name(p->codec_id, p->profile);
        snprintf(i->audio_profile, sizeof i->audio_profile, "%s", prof ? prof : "");
        av_channel_layout_describe(&p->ch_layout, i->audio_layout, sizeof i->audio_layout);
        const char *f = av_get_sample_fmt_name(p->format);
        snprintf(i->audio_sample_format, sizeof i->audio_sample_format, "%s", f ? f : "");
        i->audio_bitrate = p->bit_rate;
        const AVCodecDescriptor *cd = avcodec_descriptor_get(p->codec_id);
        if (cd && (cd->props & AV_CODEC_PROP_LOSSLESS))
            i->audio_bits = p->bits_per_raw_sample > 0 ? p->bits_per_raw_sample : p->bits_per_coded_sample;
    }
}

int tav_set_video_output(tav *t, int w, int h) {
    t->out_w = w;
    t->out_h = h;
    return 0;
}

int tav_set_audio_output(tav *t, int rate, int channels, int bits) {
    if (t->ai < 0)
        return 0;
    AVChannelLayout out;
    /* Orders as FFmpeg has them; tav_audio permutes them into ALSA's. */
    if (channels >= 8)
        out = (AVChannelLayout)AV_CHANNEL_LAYOUT_7POINT1;
    else if (channels >= 6)
        out = (AVChannelLayout)AV_CHANNEL_LAYOUT_5POINT1_BACK;
    else
        out = (AVChannelLayout)AV_CHANNEL_LAYOUT_STEREO;
    swr_free(&t->swr);
    t->req_ch = channels;
    /* 24 and 32 bits both travel as S32 (24 in the top bits). */
    enum AVSampleFormat fmt = bits > 16 ? AV_SAMPLE_FMT_S32 : AV_SAMPLE_FMT_S16;
    int r = swr_alloc_set_opts2(&t->swr, &out, fmt, rate, &t->adec->ch_layout, t->adec->sample_fmt,
                                t->adec->sample_rate, 0, NULL);
    if (r < 0)
        return r;
    /* Going down to 16 bits: dither instead of truncating. */
    if (fmt == AV_SAMPLE_FMT_S16)
        av_opt_set_int(t->swr, "dither_method", SWR_DITHER_TRIANGULAR, 0);
    if ((r = swr_init(t->swr)) < 0)
        return r;
    t->out_rate = rate;
    t->out_bits = bits > 16 ? 32 : 16;
    t->out_ch = out.nb_channels;
    /* FFmpeg: FL FR FC LFE BL BR [SL SR]. ALSA (HDA/HDMI): FL FR RL RR FC LFE [SL SR]. */
    static const int p6[8] = {0, 1, 4, 5, 2, 3, 6, 7};
    for (int c = 0; c < 8; c++)
        t->perm[c] = t->out_ch >= 6 ? p6[c] : c;
    return t->out_ch;
}

/* A timestamp of stream `idx` in µs from the file's start. */
static int64_t to_us(tav *t, int idx, int64_t ts) {
    if (ts == AV_NOPTS_VALUE)
        return AV_NOPTS_VALUE;
    return av_rescale_q(ts, t->fmt->streams[idx]->time_base, AV_TIME_BASE_Q) - t->start_us;
}

/* A duration of stream `idx` in µs. */
static int64_t dur_us(tav *t, int idx, int64_t d) {
    return av_rescale_q(d, t->fmt->streams[idx]->time_base, AV_TIME_BASE_Q);
}

/* A decoder failed a packet or a frame: skipped (the picture or sound
 * conceals it), unless it fails everything it is given. `run` counts its
 * failures in a row; 0, or the error to give up with. */
static int decode_error(tav *t, int *run, int err) {
    t->decode_errors++;
    /* Raw video is timed by counting frames: one the decoder lost still
     * takes its place, or every frame after it would come early. */
    if (t->synth && run == &t->verr_run)
        t->synth_n++;
    if (++*run >= MAX_DECODE_ERRORS)
        return err;
    return 0;
}

/* Try to take one frame out of a decoder: 1 got one, 0 needs input or is
 * drained (or failed this frame: skipped), <0 too many failures in a row. */
static int receive(tav *t, AVCodecContext *c, int idx, int *run, int64_t *pts_us) {
    int r = avcodec_receive_frame(c, t->frame);
    if (r == AVERROR(EAGAIN) || r == AVERROR_EOF)
        return 0;
    if (r < 0)
        return decode_error(t, run, r);
    *run = 0;
    *pts_us = to_us(t, idx, t->frame->best_effort_timestamp);
    return 1;
}

static int is_text_sub(const AVCodecContext *c) {
    return c->codec_descriptor && (c->codec_descriptor->props & AV_CODEC_PROP_TEXT_SUB);
}

/* One subtitle packet of the shown track: text to libass, pictures to the
 * queue (a newer picture, or an empty one, ends the one before). */
static void decode_subtitle(tav *t, AVPacket *pkt) {
    AVSubtitle sub;
    int got = 0;
    if (avcodec_decode_subtitle2(t->sdec, &sub, &got, pkt) < 0 || !got)
        return;
    /* sub.pts is in µs from the stream's origin, as the packet's. */
    int64_t pts = sub.pts != AV_NOPTS_VALUE ? sub.pts - t->start_us : to_us(t, t->si, pkt->pts);
    if (pts == AV_NOPTS_VALUE) {
        avsubtitle_free(&sub);
        return;
    }
    if (!t->sbitmap) {
        long long start = pts / 1000 + sub.start_display_time;
        long long dur = (long long)sub.end_display_time - sub.start_display_time;
        if (dur <= 0 && pkt->duration > 0)
            dur = dur_us(t, t->si, pkt->duration) / 1000;
        for (unsigned i = 0; i < sub.num_rects; i++)
            if (sub.rects[i]->ass && t->asst)
                ass_process_chunk(t->asst, sub.rects[i]->ass, (int)strlen(sub.rects[i]->ass), start, dur > 0 ? dur : 5000);
        avsubtitle_free(&sub);
        return;
    }
    int64_t start = pts + (int64_t)sub.start_display_time * 1000;
    for (int i = 0; i < t->nbsubs; i++)
        if (t->bsubs[i].start_us < start && t->bsubs[i].end_us > start)
            t->bsubs[i].end_us = start;
    if (!sub.num_rects) {
        avsubtitle_free(&sub);
        return;
    }
    if (t->nbsubs == MAX_BSUBS) {
        avsubtitle_free(&t->bsubs[0].sub);
        memmove(t->bsubs, t->bsubs + 1, sizeof t->bsubs[0] * (MAX_BSUBS - 1));
        t->nbsubs--;
    }
    struct bsub *b = &t->bsubs[t->nbsubs++];
    b->sub = sub;
    b->start_us = start;
    b->end_us = sub.end_display_time && sub.end_display_time != UINT32_MAX ? pts + (int64_t)sub.end_display_time * 1000
                                                                           : INT64_MAX;
}

/* Decoding towards a seek's target: frames nothing refers to are skipped
 * until a packet near the target, from which every frame is decoded whole. */
static void preroll_packet(tav *t, const AVPacket *pkt) {
    int64_t ts = to_us(t, t->vi, pkt->pts != AV_NOPTS_VALUE ? pkt->pts : pkt->dts);
    int64_t d = pkt->duration > 0 ? dur_us(t, t->vi, pkt->duration) : 0;
    /* A frame's length of margin: the player keeps a frame from half a
     * frame before the target. */
    if (d <= 0 || d > 200000)
        d = 50000;
    if (ts == AV_NOPTS_VALUE || ts + d >= t->skip_until) {
        t->vdec->skip_frame = AVDISCARD_DEFAULT;
        t->skip_until = AV_NOPTS_VALUE;
    }
}

int tav_next(tav *t, int64_t *pts_us) {
    for (;;) {
        /* The video came to the CPU, which must not decode it. */
        if (t->sw_refused)
            return TAV_ENOSOFTWARE;
        /* Drain what the decoders already have. */
        if (t->vdec) {
            int r = receive(t, t->vdec, t->vi, &t->verr_run, pts_us);
            if (r < 0)
                return r;
            if (r == 1 && t->no_sw && t->be != &m2m_backend && !hw_frame(t, t->frame)) {
                /* A decoder that never asks for a format (get_hw_format)
                 * decoded it in software: not shown. */
                av_frame_unref(t->frame);
                t->sw_refused = 1;
                return TAV_ENOSOFTWARE;
            }
            if (r == 1) {
                av_frame_unref(t->vlast);
                t->frames_decoded++;
                t->last_format = t->frame->format;
                t->gpu_frames += hw_frame(t, t->frame);
                /* GPU frames stay on the GPU until shown (tav_video). */
                av_frame_move_ref(t->vlast, t->frame);
                if (t->synth)
                    *pts_us = av_rescale_q(t->synth_n++, av_inv_q(t->synth_fps), AV_TIME_BASE_Q);
                t->vpts_us = *pts_us;
                return TAV_VIDEO;
            }
        }
        if (t->adec) {
            int r = receive(t, t->adec, t->ai, &t->aerr_run, pts_us);
            if (r < 0)
                return r;
            if (r == 1) {
                t->apts_us = *pts_us;
                return TAV_AUDIO;
            }
        }
        if (t->eof_sent)
            return TAV_EOF;
        int r = av_read_frame(t->fmt, t->pkt);
        if (r == AVERROR_EOF) {
            /* Flush the decoders: the last frames come out above. */
            if (t->vdec)
                avcodec_send_packet(t->vdec, NULL);
            if (t->adec)
                avcodec_send_packet(t->adec, NULL);
            t->eof_sent = 1;
            continue;
        }
        if (r == AVERROR(EAGAIN))
            continue;
        if (r < 0)
            return r; /* the file can't be read further */
        if (t->sdec && t->pkt->stream_index == t->si) {
            decode_subtitle(t, t->pkt);
            av_packet_unref(t->pkt);
            continue;
        }
        if (t->spdif && t->pkt->stream_index == t->ai) {
            pt_write(t, t->pkt);
            av_packet_unref(t->pkt);
            if (t->iec_len >= (size_t)t->pt_ch * 2) {
                *pts_us = t->apts_us = t->iec_pts;
                return TAV_AUDIO;
            }
            continue;
        }
        int video = t->pkt->stream_index == t->vi;
        AVCodecContext *c = video ? t->vdec : t->pkt->stream_index == t->ai ? t->adec : NULL;
        if (c) {
            if (video && t->skip_until != AV_NOPTS_VALUE)
                preroll_packet(t, t->pkt);
            r = avcodec_send_packet(c, t->pkt);
            if (video && t->to_cpu) {
                if ((r = video_on_cpu(t)) < 0) {
                    av_packet_unref(t->pkt);
                    return r;
                }
                r = avcodec_send_packet(t->vdec, t->pkt);
            }
            /* A packet the decoder refuses (corrupt) is skipped. */
            if (r < 0 && r != AVERROR(EAGAIN) && (r = decode_error(t, video ? &t->verr_run : &t->aerr_run, r)) < 0) {
                av_packet_unref(t->pkt);
                return r;
            }
        }
        av_packet_unref(t->pkt);
    }
}

/* The shown frame in system memory: a hardware frame is copied out into
 * `sw`, reusing its buffers while the size and format stay the same; the
 * backend's own way first (VA-API maps), else FFmpeg's (which also turns
 * the Pis' SAND frames into planar YUV). */
static AVFrame *shown_frame(tav *t) {
    AVFrame *f = t->vlast;
    if (!hw_frame(t, f))
        return f;
    if (t->be->download && t->be->download(t, f) == 0) {
        av_frame_copy_props(t->sw, f);
        t->last_sw_format = t->sw->format;
        return t->sw;
    }
    if (t->sw->buf[0] && (t->sw->width != f->width || t->sw->height != f->height))
        av_frame_unref(t->sw);
    int e = av_hwframe_transfer_data(t->sw, f, 0);
    if (e < 0 && t->sw->buf[0]) {
        /* Its format changed (8 to 10-bit): allocate anew. */
        av_frame_unref(t->sw);
        e = av_hwframe_transfer_data(t->sw, f, 0);
    }
    if (e < 0)
        return NULL;
    av_frame_copy_props(t->sw, f);
    t->last_sw_format = t->sw->format;
    return t->sw;
}

/* swscale's YUV matrix for a frame; SD and HD differ when unspecified. */
static int sws_matrix(const AVFrame *f) {
    switch (f->colorspace) {
    case AVCOL_SPC_BT709:
        return SWS_CS_ITU709;
    case AVCOL_SPC_BT2020_NCL:
    case AVCOL_SPC_BT2020_CL:
        return SWS_CS_BT2020;
    case AVCOL_SPC_SMPTE170M:
    case AVCOL_SPC_BT470BG:
        return SWS_CS_ITU601;
    case AVCOL_SPC_SMPTE240M:
        return SWS_CS_SMPTE240M;
    case AVCOL_SPC_FCC:
        return SWS_CS_FCC;
    default:
        return f->height >= 720 ? SWS_CS_ITU709 : SWS_CS_ITU601;
    }
}

/* The scaler for this frame, output size and format (BGR0; RGB48LE for
 * tone mapping; X2RGB10LE for an HDR signal): made again only when one of
 * them changes; its slices run on every core. */
static struct SwsContext *scaler(tav *t, const AVFrame *f, int w, int h, enum AVPixelFormat dst) {
    int full = f->color_range == AVCOL_RANGE_JPEG;
    int key[8] = {f->width, f->height, f->format, sws_matrix(f), full, w, h, dst};
    if (t->sws && !memcmp(key, t->sws_key, sizeof key))
        return t->sws;
    sws_freeContext(t->sws);
    struct SwsContext *c = t->sws = sws_alloc_context();
    if (!c)
        return NULL;
    av_opt_set_int(c, "srcw", f->width, 0);
    av_opt_set_int(c, "srch", f->height, 0);
    av_opt_set_int(c, "src_format", f->format, 0);
    av_opt_set_int(c, "dstw", w, 0);
    av_opt_set_int(c, "dsth", h, 0);
    av_opt_set_int(c, "dst_format", dst, 0);
    av_opt_set_int(c, "sws_flags", dst == AV_PIX_FMT_X2RGB10LE ? (SWS_BILINEAR | SWS_FULL_CHR_H_INT) : SWS_BILINEAR, 0);
    av_opt_set_int(c, "threads", 0, 0); /* as many as there are cores */
    if (sws_init_context(c, NULL, NULL) < 0) {
        sws_freeContext(c);
        t->sws = NULL;
        return NULL;
    }
    const int *coefs = sws_getCoefficients(key[3]);
    /* Y'CbCr out (XV30, for the shell's shader): the source's matrix and
     * range kept, only scaled. */
    int yuv_out = dst == AV_PIX_FMT_XV30LE;
    sws_setColorspaceDetails(c, coefs, full, yuv_out ? coefs : sws_getCoefficients(SWS_CS_DEFAULT), yuv_out ? full : 1,
                             0, 1 << 16, 1 << 16);
    memcpy(t->sws_key, key, sizeof key);
    return c;
}

/* Blend one libass image (an alpha mask in one colour) into BGRX. */
/* A subtitle colour, in the output's format: 8-bit BT.709, or (in an HDR
 * signal) 10-bit codes of that signal. */
struct subcol {
    int c[3];
    int deep;  /* XRGB2101010 */
    int layer; /* a layer of its own: premultiplied ARGB8888 */
};

static struct subcol sub_colour(int transfer, double white, int layer, int r, int g, int b) {
    struct subcol s = {{r, g, b}, transfer != 0 && !layer, layer};
    if (transfer) {
        uint16_t o[3];
        tone_sdr_in_hdr(transfer, white > 0 ? white : TONE_SDR_WHITE, (uint8_t)r, (uint8_t)g, (uint8_t)b, o);
        /* A layer is 8 bits a colour: the signal's top 8. */
        int sh = layer ? 2 : 0;
        s.c[0] = o[0] >> sh, s.c[1] = o[1] >> sh, s.c[2] = o[2] >> sh;
    }
    return s;
}

/* `c` at opacity `a` (0..255) over pixel `p`. */
static inline uint32_t blend_px(uint32_t p, const struct subcol *c, int a) {
    int k = 255 - a;
    if (c->layer) {
        /* Over what is drawn already, alpha included (premultiplied). */
        uint32_t pa = (uint32_t)a + ((p >> 24) * k + 127) / 255;
        uint32_t r = ((uint32_t)c->c[0] * a + ((p >> 16) & 255) * k + 127) / 255;
        uint32_t g = ((uint32_t)c->c[1] * a + ((p >> 8) & 255) * k + 127) / 255;
        uint32_t b = ((uint32_t)c->c[2] * a + (p & 255) * k + 127) / 255;
        return pa << 24 | r << 16 | g << 8 | b;
    }
    if (c->deep) {
        uint32_t r = ((uint32_t)c->c[0] * a + ((p >> 20) & 1023) * k + 127) / 255;
        uint32_t g = ((uint32_t)c->c[1] * a + ((p >> 10) & 1023) * k + 127) / 255;
        uint32_t b = ((uint32_t)c->c[2] * a + (p & 1023) * k + 127) / 255;
        return r << 20 | g << 10 | b;
    }
    uint32_t r = ((uint32_t)c->c[0] * a + ((p >> 16) & 255) * k + 127) / 255;
    uint32_t g = ((uint32_t)c->c[1] * a + ((p >> 8) & 255) * k + 127) / 255;
    uint32_t b = ((uint32_t)c->c[2] * a + (p & 255) * k + 127) / 255;
    return r << 16 | g << 8 | b;
}

/* Rows drawn by the last blend_ass / draw_bitmaps calls (a layer's). */
static int drawn_y0, drawn_y1;

static void drawn_rows(int y0, int y1) {
    if (y0 < drawn_y0)
        drawn_y0 = y0;
    if (y1 > drawn_y1)
        drawn_y1 = y1;
}

static void blend_ass(uint8_t *dst, int stride, int ow, int oh, const ASS_Image *im, int transfer, double white,
                      int layer) {
    uint32_t c = im->color;
    int opacity = 255 - (int)(c & 0xff);
    if (!opacity)
        return;
    struct subcol col = sub_colour(transfer, white, layer, (int)(c >> 24), (int)(c >> 16) & 255, (int)(c >> 8) & 255);
    drawn_rows(im->dst_y < 0 ? 0 : im->dst_y, im->dst_y + im->h > oh ? oh : im->dst_y + im->h);
    for (int y = 0; y < im->h; y++) {
        int dy = im->dst_y + y;
        if (dy < 0 || dy >= oh)
            continue;
        uint32_t *row = (uint32_t *)(dst + (size_t)dy * stride);
        const uint8_t *m = im->bitmap + (size_t)y * im->stride;
        for (int x = 0; x < im->w; x++) {
            int dx = im->dst_x + x;
            if (dx < 0 || dx >= ow || !m[x])
                continue;
            row[dx] = blend_px(row[dx], &col, (m[x] * opacity + 127) / 255);
        }
    }
}

/* Text subtitles at `pts_us` over the frame: libass lays them out on the
 * whole output, the bars included (below a wide film's picture). Returns
 * whether anything was drawn. */
static int draw_ass(tav *t, uint8_t *dst, int stride, int64_t pts_us, int x0, int y0, int w, int h, int transfer) {
    const AVFrame *f = t->vlast;
    int key[6] = {t->out_w, t->out_h, x0, y0, f->width, f->height};
    if (memcmp(key, t->ass_key, sizeof key)) {
        memcpy(t->ass_key, key, sizeof key);
        ass_set_frame_size(t->assr, t->out_w, t->out_h);
        ass_set_storage_size(t->assr, f->width, f->height);
        ass_set_margins(t->assr, y0, t->out_h - y0 - h, x0, t->out_w - x0 - w);
        ass_set_use_margins(t->assr, 1);
    }
    int drew = 0;
    for (ASS_Image *im = ass_render_frame(t->assr, t->asst, pts_us / 1000, NULL); im; im = im->next) {
        blend_ass(dst, stride, t->out_w, t->out_h, im, transfer, t->style_hdr_white, 0);
        drew = 1;
    }
    return drew;
}

/* Picture subtitles showing at `pts_us`, scaled from their canvas (the
 * disc's frame, usually the video's size) onto the picture. */
static int draw_bitmaps_to(tav *t, uint8_t *dst, int stride, int64_t pts_us, int x0, int y0, int w, int h, int transfer, int layer);

static int draw_bitmaps(tav *t, uint8_t *dst, int stride, int64_t pts_us, int x0, int y0, int w, int h, int transfer) {
    return draw_bitmaps_to(t, dst, stride, pts_us, x0, y0, w, h, transfer, 0);
}

/* Picture subtitles no longer shown at `pts_us` go. */
static void bsubs_expire(tav *t, int64_t pts_us) {
    int keep = 0;
    for (int i = 0; i < t->nbsubs; i++) {
        if (t->bsubs[i].end_us <= pts_us)
            avsubtitle_free(&t->bsubs[i].sub);
        else
            t->bsubs[keep++] = t->bsubs[i];
    }
    t->nbsubs = keep;
}

static int draw_bitmaps_to(tav *t, uint8_t *dst, int stride, int64_t pts_us, int x0, int y0, int w, int h, int transfer, int layer) {
    /* Gone for good: before the shown frame. */
    bsubs_expire(t, pts_us);
    int cw = t->sdec->width > 0 ? t->sdec->width : t->vlast->width;
    int ch = t->sdec->height > 0 ? t->sdec->height : t->vlast->height;
    if (cw <= 0 || ch <= 0)
        return 0;
    int drew = 0;
    for (int i = 0; i < t->nbsubs; i++) {
        struct bsub *b = &t->bsubs[i];
        if (b->start_us > pts_us)
            continue;
        for (unsigned n = 0; n < b->sub.num_rects; n++) {
            const AVSubtitleRect *r = b->sub.rects[n];
            if (r->type != SUBTITLE_BITMAP || r->w <= 0 || r->h <= 0 || !r->data[1])
                continue;
            const uint32_t *pal = (const uint32_t *)r->data[1];
            /* Its colours in the output's format (r->nb_colors of them). */
            struct subcol cols[256];
            int ncol = r->nb_colors > 0 && r->nb_colors <= 256 ? r->nb_colors : 256;
            for (int i = 0; i < ncol; i++)
                cols[i] = sub_colour(transfer, t->style_hdr_white, layer, (int)(pal[i] >> 16) & 255, (int)(pal[i] >> 8) & 255, (int)pal[i] & 255);
            int dx0 = x0 + (int)((int64_t)r->x * w / cw), dy0 = y0 + (int)((int64_t)r->y * h / ch);
            int dw = (int)((int64_t)r->w * w / cw), dh = (int)((int64_t)r->h * h / ch);
            drawn_rows(dy0 < 0 ? 0 : dy0, dy0 + dh > t->out_h ? t->out_h : dy0 + dh);
            for (int y = 0; y < dh; y++) {
                int oy = dy0 + y;
                if (oy < 0 || oy >= t->out_h)
                    continue;
                const uint8_t *src = r->data[0] + (size_t)(y * r->h / dh) * r->linesize[0];
                uint32_t *row = (uint32_t *)(dst + (size_t)oy * stride);
                for (int x = 0; x < dw; x++) {
                    int ox = dx0 + x;
                    if (ox < 0 || ox >= t->out_w)
                        continue;
                    int idx = src[x * r->w / dw];
                    int a = idx < ncol ? (int)(pal[idx] >> 24) : 0;
                    if (!a)
                        continue;
                    row[ox] = blend_px(row[ox], &cols[idx], a);
                    drew = 1;
                }
            }
        }
    }
    return drew;
}

/* A frame's transfer as tav_info.transfer: 1 PQ, 2 HLG, 0 SDR. */
static int frame_transfer(tav *t, const AVFrame *f) {
    enum AVColorTransferCharacteristic trc = f->color_trc;
    if (trc == AVCOL_TRC_UNSPECIFIED && t->vi >= 0)
        trc = t->fmt->streams[t->vi]->codecpar->color_trc;
    return trc == AVCOL_TRC_SMPTE2084 ? TONE_PQ : trc == AVCOL_TRC_ARIB_STD_B67 ? TONE_HLG : 0;
}

/* The content's peak brightness in nits: MaxCLL, else the mastering
 * display's peak, from the frame (HEVC SEI) or the stream (Matroska, MP4);
 * the last seen is kept (SEI often comes with keyframes only), 1000 until
 * then. */
static double content_peak(tav *t, const AVFrame *f) {
    const AVFrameSideData *sd = av_frame_get_side_data(f, AV_FRAME_DATA_CONTENT_LIGHT_LEVEL);
    if (sd && ((const AVContentLightMetadata *)sd->data)->MaxCLL)
        return t->hdr_peak = ((const AVContentLightMetadata *)sd->data)->MaxCLL;
    sd = av_frame_get_side_data(f, AV_FRAME_DATA_MASTERING_DISPLAY_METADATA);
    if (sd && ((const AVMasteringDisplayMetadata *)sd->data)->has_luminance)
        return t->hdr_peak = av_q2d(((const AVMasteringDisplayMetadata *)sd->data)->max_luminance);
    if (t->hdr_peak > 0)
        return t->hdr_peak;
    const AVCodecParameters *p = t->fmt->streams[t->vi]->codecpar;
    const AVPacketSideData *psd = av_packet_side_data_get(p->coded_side_data, p->nb_coded_side_data, AV_PKT_DATA_CONTENT_LIGHT_LEVEL);
    if (psd && ((const AVContentLightMetadata *)psd->data)->MaxCLL)
        return t->hdr_peak = ((const AVContentLightMetadata *)psd->data)->MaxCLL;
    psd = av_packet_side_data_get(p->coded_side_data, p->nb_coded_side_data, AV_PKT_DATA_MASTERING_DISPLAY_METADATA);
    if (psd && ((const AVMasteringDisplayMetadata *)psd->data)->has_luminance)
        return t->hdr_peak = av_q2d(((const AVMasteringDisplayMetadata *)psd->data)->max_luminance);
    return t->hdr_peak = 1000;
}

void tav_set_tone_mapping(tav *t, int profile) {
    t->tone_profile = profile;
}

void tav_set_hdr_output(tav *t, int transfer) {
    t->out_transfer = transfer == TONE_PQ || transfer == TONE_HLG ? transfer : 0;
    /* In HDR, nothing to tone-map: the GPU's surfaces for it can go (those
     * still on screen are kept by their frames). */
    if (t->out_transfer)
        hw_release(t);
}

static void no_free(void *opaque, uint8_t *data) {
    (void)opaque;
    (void)data;
}

/* Where the picture goes in the output: as large as fits, keeping its
 * shape (sample aspect included), centred; black bars fill the rest. */
static void fit_picture(const tav *t, const AVFrame *f, int *x0, int *y0, int *w, int *h) {
    AVRational sar = f->sample_aspect_ratio.num ? f->sample_aspect_ratio : (AVRational){1, 1};
    /* The visible picture (a GPU frame may keep a left or top crop). */
    int fw = f->width - (int)(f->crop_left + f->crop_right), fh = f->height - (int)(f->crop_top + f->crop_bottom);
    double aspect = (double)fw * sar.num / ((double)fh * sar.den);
    *w = t->out_w;
    *h = (int)(t->out_w / aspect + 0.5);
    if (*h > t->out_h) {
        *h = t->out_h;
        *w = (int)(t->out_h * aspect + 0.5);
    }
    *w &= ~1;
    *h &= ~1;
    *x0 = (t->out_w - *w) / 2;
    *y0 = (t->out_h - *h) / 2;
}

/* ------------------------------------------------- display planes ---- */

/* The table index of the surface known as `id` in the pool of `f`; -1 if
 * it isn't in the table yet (there is room for it), -2 if it can't be. A
 * new surface pool (the decoder started again: new size, new stream)
 * empties the table. */
static int known_surface(tav *t, const AVFrame *f, uintptr_t id, char *why, int whylen) {
    if (!t->gpool || t->gpool->data != f->hw_frames_ctx->data) {
        gsurf_clear(t);
        if (!(t->gpool = av_buffer_ref(f->hw_frames_ctx))) {
            snprintf(why, whylen, "out of memory");
            return -2;
        }
    }
    for (int i = 0; i < t->ngsurf; i++)
        if (t->gid[i] == id)
            return i;
    if (t->ngsurf == TAV_MAX_SURFACES) {
        snprintf(why, whylen, "more than %d decoder surfaces", TAV_MAX_SURFACES);
        return -2;
    }
    return -1;
}

/* The table index of the surface behind a DRM-PRIME frame (the Pis'
 * decoders: its DMA-BUFs dup'ed the first time it is seen, NV12 or P030
 * in Broadcom's SAND128 layout, as the modifier says); <0 if it can't be. */
static int plane_surface_drm(tav *t, const AVFrame *f, char *why, int whylen) {
    const AVDRMFrameDescriptor *d = (const AVDRMFrameDescriptor *)f->data[0];
    if (!d || d->nb_objects < 1 || d->nb_objects > 4 || d->nb_layers != 1 || d->layers[0].nb_planes < 1 ||
        d->layers[0].nb_planes > 4) {
        snprintf(why, whylen, "frames in %d buffers, %d layers", d ? d->nb_objects : 0, d ? d->nb_layers : 0);
        return -1;
    }
    const AVDRMLayerDescriptor *l = &d->layers[0];
    for (int p = 0; p < l->nb_planes; p++)
        if (l->planes[p].object_index < 0 || l->planes[p].object_index >= d->nb_objects) {
            snprintf(why, whylen, "a plane outside the frame's buffers");
            return -1;
        }
    uintptr_t id = (uintptr_t)d->objects[0].fd;
    int i = known_surface(t, f, id, why, whylen);
    if (i != -1)
        return i < 0 ? -1 : i;
    tav_surface *s = &t->gsurf[t->ngsurf];
    memset(s, 0, sizeof *s);
    for (int p = 0; p < 4; p++)
        s->fd[p] = -1;
    /* The surface's whole size, as a VA surface's: the frame's own may be
     * cropped. */
    const AVHWFramesContext *fc = (const AVHWFramesContext *)f->hw_frames_ctx->data;
    s->width = fc->width;
    s->height = fc->height;
    s->fourcc = l->format;
    s->modifier = d->objects[l->planes[0].object_index].format_modifier;
    s->planes = l->nb_planes;
    /* One fd of ours per buffer (FFmpeg keeps its own): planes of one
     * buffer share it. */
    int mine[4] = {-1, -1, -1, -1};
    for (int p = 0; p < l->nb_planes; p++) {
        int o = l->planes[p].object_index;
        if (mine[o] < 0 && (mine[o] = fcntl(d->objects[o].fd, F_DUPFD_CLOEXEC, 3)) < 0) {
            surface_close(s);
            snprintf(why, whylen, "can't keep the decoder's buffers");
            return -1;
        }
        s->fd[p] = mine[o];
        s->offset[p] = (uint32_t)l->planes[p].offset;
        s->pitch[p] = (uint32_t)l->planes[p].pitch;
    }
    t->gid[t->ngsurf] = id;
    return t->ngsurf++;
}

#ifdef TAV_VAAPI
/* The picture's format from a surface exported a layer per plane: NV12
 * (R8 + GR88) or P010 (R16 + GR1616); 0 for anything else. */
static uint32_t composed_fourcc(const VADRMPRIMESurfaceDescriptor *d) {
    if (d->num_layers != 2)
        return 0;
    uint32_t y = d->layers[0].drm_format, uv = d->layers[1].drm_format;
    if (y == DRM_FOURCC('R', '8', ' ', ' ') && uv == DRM_FOURCC('G', 'R', '8', '8'))
        return DRM_FOURCC('N', 'V', '1', '2');
    if (y == DRM_FOURCC('R', '1', '6', ' ') && uv == DRM_FOURCC('G', 'R', '3', '2'))
        return DRM_FOURCC('P', '0', '1', '0');
    return 0;
}

/* The table index of the surface behind a VAAPI frame, exporting it as a
 * DMA-BUF the first time it is seen; <0 if it can't be. */
static int plane_surface_va(tav *t, const AVFrame *f, char *why, int whylen) {
    AVHWFramesContext *fc = (AVHWFramesContext *)f->hw_frames_ctx->data;
    VASurfaceID id = (VASurfaceID)(uintptr_t)f->data[3];
    int known = known_surface(t, f, id, why, whylen);
    if (known != -1)
        return known < 0 ? -1 : known;
    VADisplay dpy = ((AVVAAPIDeviceContext *)fc->device_ctx->hwctx)->display;
    VADRMPRIMESurfaceDescriptor d;
    VAStatus st = vaExportSurfaceHandle(dpy, id, VA_SURFACE_ATTRIB_MEM_TYPE_DRM_PRIME_2,
                                        VA_EXPORT_SURFACE_READ_ONLY | VA_EXPORT_SURFACE_COMPOSED_LAYERS, &d);
    int separate = 0;
    if (st != VA_STATUS_SUCCESS) {
        /* A layer per plane: all nvidia-vaapi-driver exports (decision
         * 0046). Put back together into the picture's format below. */
        st = vaExportSurfaceHandle(dpy, id, VA_SURFACE_ATTRIB_MEM_TYPE_DRM_PRIME_2,
                                   VA_EXPORT_SURFACE_READ_ONLY | VA_EXPORT_SURFACE_SEPARATE_LAYERS, &d);
        separate = 1;
    }
    if (st != VA_STATUS_SUCCESS) {
        snprintf(why, whylen, "the driver can't export its surfaces (%s)", vaErrorStr(st));
        return -1;
    }
    /* The picture as one layer: its format, and each plane's buffer,
     * offset and pitch. Composed: one layer, its planes in one buffer
     * (Intel) or one buffer each (Mesa's drivers may). Separate: one
     * single-plane layer per plane. */
    uint32_t fourcc = 0, nplanes = 0, obj[4] = {0}, off[4] = {0}, pitch[4] = {0};
    int bad = d.num_objects < 1 || d.num_objects > 4;
    if (!bad && !separate) {
        bad = d.num_layers != 1 || d.layers[0].num_planes < 1 || d.layers[0].num_planes > 4;
        if (!bad) {
            fourcc = d.layers[0].drm_format;
            nplanes = d.layers[0].num_planes;
            for (uint32_t p = 0; p < nplanes; p++) {
                obj[p] = d.layers[0].object_index[p];
                off[p] = d.layers[0].offset[p];
                pitch[p] = d.layers[0].pitch[p];
            }
        }
    } else if (!bad) {
        fourcc = composed_fourcc(&d);
        bad = !fourcc || d.layers[0].num_planes != 1 || d.layers[1].num_planes != 1;
        nplanes = 2;
        for (uint32_t p = 0; !bad && p < nplanes; p++) {
            obj[p] = d.layers[p].object_index[0];
            off[p] = d.layers[p].offset[0];
            pitch[p] = d.layers[p].pitch[0];
        }
    }
    for (uint32_t p = 0; !bad && p < nplanes; p++)
        bad = obj[p] >= d.num_objects;
    if (bad) {
        for (uint32_t i = 0; i < d.num_objects && i < 4; i++)
            close(d.objects[i].fd);
        snprintf(why, whylen, "surfaces in %u buffers, %u layers", d.num_objects, d.num_layers);
        return -1;
    }
    tav_surface *s = &t->gsurf[t->ngsurf];
    memset(s, 0, sizeof *s);
    for (int p = 0; p < 4; p++)
        s->fd[p] = -1;
    s->width = d.width;
    s->height = d.height;
    s->fourcc = fourcc;
    s->modifier = d.objects[obj[0]].drm_format_modifier;
    s->planes = nplanes;
    for (uint32_t p = 0; p < s->planes; p++) {
        s->fd[p] = d.objects[obj[p]].fd;
        s->offset[p] = off[p];
        s->pitch[p] = pitch[p];
    }
    /* Buffers no plane uses (none expected) aren't kept. */
    for (uint32_t i = 0; i < d.num_objects; i++) {
        int used = 0;
        for (uint32_t p = 0; p < s->planes; p++)
            used |= obj[p] == i;
        if (!used)
            close(d.objects[i].fd);
    }
    t->gid[t->ngsurf] = id;
    return t->ngsurf++;
}
#endif

/* The shell's shader can tone-map the backend's frames (see
 * hw_backend.shader_imports). */
static int shell_can_tone_map(const tav *t) {
    return t->shell_tone_map && !t->out_transfer && t->be && t->be->shader_imports;
}

/* The shell's shader can tone-map frames made by the CPU (tav_video_ex):
 * decoded in software, or copied out of the decoder's memory. */
static int shell_tone_maps_pixels(const tav *t) {
    static int xv30 = -1;
    if (xv30 < 0)
        xv30 = sws_isSupportedOutput(AV_PIX_FMT_XV30LE) > 0;
    return t->shell_tone_map && !t->out_transfer && xv30;
}

/* A frame's YCbCr matrix as tav_plane_frame.encoding. */
static int frame_encoding(const AVFrame *f, int transfer) {
    switch (f->colorspace) {
    case AVCOL_SPC_BT2020_NCL:
    case AVCOL_SPC_BT2020_CL:
        return 2;
    case AVCOL_SPC_BT709:
        return 1;
    case AVCOL_SPC_SMPTE170M:
    case AVCOL_SPC_BT470BG:
        return 0;
    default:
        return transfer ? 2 : f->height >= 720 ? 1 : 0;
    }
}

/* ------------------------------------------ tone mapping on the GPU ---- */

static const char *tone_names[] = {"Natural", "Bright", "Filmic", "Reference"};

static int tone_profile(const tav *t) {
    return t->tone_profile >= 0 && t->tone_profile <= 3 ? t->tone_profile : TONE_NATURAL;
}

#ifdef TAV_VAAPI
static void vpp_free(tav *t) {
    if (t->vpp_state == 1 && t->hw) {
        VADisplay dpy = ((AVVAAPIDeviceContext *)((AVHWDeviceContext *)t->hw->data)->hwctx)->display;
        vaDestroyContext(dpy, t->vpp_context);
        vaDestroyConfig(dpy, t->vpp_config);
    }
    av_buffer_unref(&t->vpp_frames);
    if (t->vpp_state == 1)
        t->vpp_state = 0;
}

/* The GPU gives up on tone mapping for the rest of the title: frames are
 * tone-mapped by the CPU from now on, and the information panel says why. */
static int vpp_fail(tav *t, const char *what, VAStatus st) {
    vpp_free(t);
    t->vpp_state = -1;
    if (st != VA_STATUS_SUCCESS)
        snprintf(t->vpp_why, sizeof t->vpp_why, "the GPU can't tone-map: %s (%s)", what, vaErrorStr(st));
    else
        snprintf(t->vpp_why, sizeof t->vpp_why, "the GPU can't tone-map: %s", what);
    return -1;
}

/* A video processing context for w x h frames, with the driver's HDR to
 * SDR tone mapping (Intel's iHD has it; Mesa's drivers don't), and a pool
 * of NV12 surfaces for what it makes. 0 when ready. */
static int vpp_setup(tav *t, const AVFrame *f, int w, int h) {
    if (t->vpp_state == -1)
        return -1;
    if (t->vpp_state == 1 && t->vpp_w == w && t->vpp_h == h)
        return 0;
    vpp_free(t);
    AVHWFramesContext *fc = (AVHWFramesContext *)f->hw_frames_ctx->data;
    VADisplay dpy = ((AVVAAPIDeviceContext *)fc->device_ctx->hwctx)->display;
    VAConfigID config;
    VAContextID context;
    VAStatus st = vaCreateConfig(dpy, VAProfileNone, VAEntrypointVideoProc, NULL, 0, &config);
    if (st != VA_STATUS_SUCCESS)
        return vpp_fail(t, "no video processing", st);
    st = vaCreateContext(dpy, config, w, h, VA_PROGRESSIVE, NULL, 0, &context);
    if (st != VA_STATUS_SUCCESS) {
        vaDestroyConfig(dpy, config);
        return vpp_fail(t, "no video processing", st);
    }
    t->vpp_config = config;
    t->vpp_context = context;
    t->vpp_state = 1; /* so that vpp_free destroys them from here on */
    VAProcFilterType filters[VAProcFilterCount];
    unsigned int nf = VAProcFilterCount;
    st = vaQueryVideoProcFilters(dpy, context, filters, &nf);
    int has = 0;
    for (unsigned int i = 0; st == VA_STATUS_SUCCESS && i < nf; i++)
        has |= filters[i] == VAProcFilterHighDynamicRangeToneMapping;
    if (!has)
        return vpp_fail(t, "the driver has no HDR tone mapping", VA_STATUS_SUCCESS);
    VAProcFilterCapHighDynamicRange caps[VAProcHighDynamicRangeMetadataTypeCount];
    unsigned int nc = VAProcHighDynamicRangeMetadataTypeCount;
    st = vaQueryVideoProcFilterCaps(dpy, context, VAProcFilterHighDynamicRangeToneMapping, caps, &nc);
    has = 0;
    for (unsigned int i = 0; st == VA_STATUS_SUCCESS && i < nc; i++)
        has |= caps[i].metadata_type == VAProcHighDynamicRangeMetadataHDR10 && (caps[i].caps_flag & VA_TONE_MAPPING_HDR_TO_SDR);
    if (!has)
        return vpp_fail(t, "the driver has no HDR10 to SDR tone mapping", st);
    /* Surfaces made as needed and reused (a pool that grows to what the
     * plane holds at once), each exported once like the decoder's. */
    t->vpp_frames = av_hwframe_ctx_alloc(fc->device_ref);
    if (!t->vpp_frames)
        return vpp_fail(t, "out of memory", VA_STATUS_SUCCESS);
    AVHWFramesContext *out = (AVHWFramesContext *)t->vpp_frames->data;
    out->format = AV_PIX_FMT_VAAPI;
    out->sw_format = AV_PIX_FMT_NV12;
    out->width = w;
    out->height = h;
    out->initial_pool_size = 0;
    if (av_hwframe_ctx_init(t->vpp_frames) < 0)
        return vpp_fail(t, "no NV12 surfaces", VA_STATUS_SUCCESS);
    t->vpp_w = w;
    t->vpp_h = h;
    return 0;
}

/* The content's mastering display: from the frame (HEVC SEI), the stream
 * (Matroska, MP4) or the first frame's SEI; NULL if none. */
static const AVMasteringDisplayMetadata *mastering(const tav *t, const AVFrame *f) {
    const AVFrameSideData *sd = av_frame_get_side_data(f, AV_FRAME_DATA_MASTERING_DISPLAY_METADATA);
    if (sd)
        return (const void *)sd->data;
    const AVCodecParameters *p = t->fmt->streams[t->vi]->codecpar;
    const AVPacketSideData *psd = av_packet_side_data_get(p->coded_side_data, p->nb_coded_side_data, AV_PKT_DATA_MASTERING_DISPLAY_METADATA);
    if (psd)
        return (const void *)psd->data;
    return t->has_first_md ? &t->first_md : NULL;
}

/* VA-API's chroma siting for a frame's. */
static uint8_t va_siting(enum AVChromaLocation loc) {
    switch (loc) {
    case AVCHROMA_LOC_LEFT:
        return VA_CHROMA_SITING_VERTICAL_CENTER | VA_CHROMA_SITING_HORIZONTAL_LEFT;
    case AVCHROMA_LOC_CENTER:
        return VA_CHROMA_SITING_VERTICAL_CENTER | VA_CHROMA_SITING_HORIZONTAL_CENTER;
    case AVCHROMA_LOC_TOPLEFT:
        return VA_CHROMA_SITING_VERTICAL_TOP | VA_CHROMA_SITING_HORIZONTAL_LEFT;
    case AVCHROMA_LOC_TOP:
        return VA_CHROMA_SITING_VERTICAL_TOP | VA_CHROMA_SITING_HORIZONTAL_CENTER;
    default:
        return VA_CHROMA_SITING_UNKNOWN;
    }
}

/* The last frame (HDR10, on the GPU) tone-mapped into a new NV12 BT.709
 * surface by the GPU: a frame of `vpp_frames`, or NULL (`why` says why;
 * the GPU is then given up on, see vpp_fail). The driver's curve maps the
 * content's peak brightness (content_peak, as the CPU's curves) to SDR
 * white; it is told through the frame's HDR10 metadata. */
static AVFrame *vpp_tone_map(tav *t, const AVFrame *f, double peak, char *why, int whylen) {
    int w = f->width - (int)(f->crop_left + f->crop_right);
    int h = f->height - (int)(f->crop_top + f->crop_bottom);
    AVFrame *out = NULL;
    if (vpp_setup(t, f, w, h) < 0)
        goto fail;
    out = av_frame_alloc();
    if (!out || av_hwframe_get_buffer(t->vpp_frames, out, 0) < 0) {
        vpp_fail(t, "no free NV12 surface", VA_STATUS_SUCCESS);
        goto fail;
    }
    av_frame_copy_props(out, f);
    out->crop_left = out->crop_right = out->crop_top = out->crop_bottom = 0;
    out->color_primaries = AVCOL_PRI_BT709;
    out->color_trc = AVCOL_TRC_BT709;
    out->colorspace = AVCOL_SPC_BT709;
    out->color_range = AVCOL_RANGE_MPEG;
    av_frame_remove_side_data(out, AV_FRAME_DATA_MASTERING_DISPLAY_METADATA);
    av_frame_remove_side_data(out, AV_FRAME_DATA_CONTENT_LIGHT_LEVEL);

    /* HDR10 metadata in VA-API's units: chromaticity in 0.00002, mastering
     * luminance in 0.0001 nits, primaries in G, B, R order (as HEVC's SEI).
     * The peak is the content's, as the CPU's curves take it. */
    VAHdrMetaDataHDR10 *md = &t->vpp_md;
    memset(md, 0, sizeof *md);
    const AVMasteringDisplayMetadata *m = mastering(t, f);
    if (m && m->has_primaries) {
        static const int order[3] = {1, 2, 0};
        for (int i = 0; i < 3; i++) {
            md->display_primaries_x[i] = (uint16_t)FFMIN(lrint(50000 * av_q2d(m->display_primaries[order[i]][0])), 50000);
            md->display_primaries_y[i] = (uint16_t)FFMIN(lrint(50000 * av_q2d(m->display_primaries[order[i]][1])), 50000);
        }
        md->white_point_x = (uint16_t)FFMIN(lrint(50000 * av_q2d(m->white_point[0])), 50000);
        md->white_point_y = (uint16_t)FFMIN(lrint(50000 * av_q2d(m->white_point[1])), 50000);
    } else {
        /* BT.2020 primaries, D65: what HDR10 is mastered in. */
        static const uint16_t x[3] = {8500, 6550, 35400}, y[3] = {39850, 2300, 14600};
        memcpy(md->display_primaries_x, x, sizeof x);
        memcpy(md->display_primaries_y, y, sizeof y);
        md->white_point_x = 15635;
        md->white_point_y = 16450;
    }
    md->max_display_mastering_luminance = (uint32_t)lrint(peak * 10000);
    md->min_display_mastering_luminance = m && m->has_luminance ? (uint32_t)FFMIN(lrint(av_q2d(m->min_luminance) * 10000), md->max_display_mastering_luminance) : 50;
    md->max_content_light_level = (uint16_t)FFMIN(lrint(peak), 65535);
    const AVFrameSideData *sd = av_frame_get_side_data(f, AV_FRAME_DATA_CONTENT_LIGHT_LEVEL);
    if (sd)
        md->max_pic_average_light_level = (uint16_t)((const AVContentLightMetadata *)sd->data)->MaxFALL;
    else if (t->has_first_cll)
        md->max_pic_average_light_level = (uint16_t)t->first_cll.MaxFALL;

    AVHWFramesContext *fc = (AVHWFramesContext *)f->hw_frames_ctx->data;
    VADisplay dpy = ((AVVAAPIDeviceContext *)fc->device_ctx->hwctx)->display;
    VAProcFilterParameterBufferHDRToneMapping tm = {
        .type = VAProcFilterHighDynamicRangeToneMapping,
        .data = {.metadata_type = VAProcHighDynamicRangeMetadataHDR10, .metadata = md, .metadata_size = sizeof *md},
    };
    VABufferID bufs[2] = {VA_INVALID_ID, VA_INVALID_ID};
    VAStatus st = vaCreateBuffer(dpy, t->vpp_context, VAProcFilterParameterBufferType, sizeof tm, 1, &tm, &bufs[0]);
    if (st != VA_STATUS_SUCCESS) {
        vpp_fail(t, "filter parameters", st);
        goto fail;
    }
    VARectangle region = {(int16_t)f->crop_left, (int16_t)f->crop_top, (uint16_t)w, (uint16_t)h};
    int bt709 = f->color_primaries == AVCOL_PRI_BT709;
    VAProcPipelineParameterBuffer pp = {
        .surface = (VASurfaceID)(uintptr_t)f->data[3],
        .surface_region = &region,
        .surface_color_standard = VAProcColorStandardExplicit,
        .output_region = NULL,
        .output_background_color = 0xff000000,
        .output_color_standard = VAProcColorStandardExplicit,
        .filter_flags = VA_FRAME_PICTURE,
        .filters = &bufs[0],
        .num_filters = 1,
        .input_color_properties = {
            .chroma_sample_location = va_siting(f->chroma_location),
            .color_range = f->color_range == AVCOL_RANGE_JPEG ? VA_SOURCE_RANGE_FULL : VA_SOURCE_RANGE_REDUCED,
            .colour_primaries = bt709 ? AVCOL_PRI_BT709 : AVCOL_PRI_BT2020,
            .transfer_characteristics = AVCOL_TRC_SMPTE2084,
            .matrix_coefficients = f->colorspace == AVCOL_SPC_BT709 ? AVCOL_SPC_BT709 : AVCOL_SPC_BT2020_NCL,
        },
        .output_color_properties = {
            .chroma_sample_location = VA_CHROMA_SITING_VERTICAL_CENTER | VA_CHROMA_SITING_HORIZONTAL_LEFT,
            .color_range = VA_SOURCE_RANGE_REDUCED,
            .colour_primaries = AVCOL_PRI_BT709,
            .transfer_characteristics = AVCOL_TRC_BT709,
            .matrix_coefficients = AVCOL_SPC_BT709,
        },
    };
    st = vaCreateBuffer(dpy, t->vpp_context, VAProcPipelineParameterBufferType, sizeof pp, 1, &pp, &bufs[1]);
    if (st != VA_STATUS_SUCCESS) {
        vaDestroyBuffer(dpy, bufs[0]);
        vpp_fail(t, "pipeline parameters", st);
        goto fail;
    }
    VASurfaceID target = (VASurfaceID)(uintptr_t)out->data[3];
    st = vaBeginPicture(dpy, t->vpp_context, target);
    if (st == VA_STATUS_SUCCESS) {
        VAStatus rs = vaRenderPicture(dpy, t->vpp_context, &bufs[1], 1);
        st = vaEndPicture(dpy, t->vpp_context);
        if (rs != VA_STATUS_SUCCESS)
            st = rs;
    }
    vaDestroyBuffer(dpy, bufs[1]);
    vaDestroyBuffer(dpy, bufs[0]);
    if (st != VA_STATUS_SUCCESS) {
        vpp_fail(t, "processing failed", st);
        goto fail;
    }
    return out;
fail:
    av_frame_free(&out);
    snprintf(why, whylen, "%s", t->vpp_why);
    return NULL;
}
#endif

#ifdef TAV_VAAPI
/* VA-API's video processing tone-maps HDR10 for an SDR screen with its one
 * curve, where the driver has it (Intel's iHD). */
static int va_tone_blocker(tav *t, const AVFrame *f, int transfer, char *why, int whylen) {
    if (transfer != TONE_PQ) {
        snprintf(why, whylen, "HLG tone-mapped by the CPU");
        return 1;
    }
    /* The driver has one curve, close to Natural (BT.2390); the others are
     * the CPU's own. */
    if (tone_profile(t) != TONE_NATURAL) {
        snprintf(why, whylen, "%s tone mapping is done by the CPU", tone_names[tone_profile(t)]);
        return 1;
    }
    if (t->vpp_state == -1) {
        snprintf(why, whylen, "%s", t->vpp_why);
        return 1;
    }
    int w = f->width - (int)(f->crop_left + f->crop_right);
    int h = f->height - (int)(f->crop_top + f->crop_bottom);
    if (vpp_setup(t, f, w, h) < 0) {
        snprintf(why, whylen, "%s", t->vpp_why);
        return 1;
    }
    return 0;
}

/* Which VA-API driver (and so which GPU) decodes: libva's own description,
 * asked at run time so libva stays optional. */
static void va_describe(tav *t, char *out, int len) {
    AVHWDeviceContext *dev = (AVHWDeviceContext *)t->hw->data;
    void *display = dev->hwctx ? *(void **)dev->hwctx : NULL;
    void *va = dlopen("libva.so.2", RTLD_LAZY | RTLD_NOLOAD);
    if (!va)
        va = dlopen("libva.so.2", RTLD_LAZY);
    const char *(*vendor)(void *) = va ? (const char *(*)(void *))dlsym(va, "vaQueryVendorString") : NULL;
    if (vendor && display)
        snprintf(out, len, "%s", vendor(display));
}

/* Map the surface and copy it out with streaming loads: GPU memory is
 * mapped uncached, where plain copies crawl. A 4K 10-bit frame on i915
 * (Tiger Lake): 19 ms through av_hwframe_transfer_data (the driver copies
 * it first), 13 ms this way, most of it the mapping. */
static int va_download(tav *t, const AVFrame *f) {
    AVFrame *map = av_frame_alloc();
    if (!map)
        return AVERROR(ENOMEM);
    map->format = ((AVHWFramesContext *)f->hw_frames_ctx->data)->sw_format;
    /* Direct: the surface itself (no copy by the driver first). */
    int r = av_hwframe_map(map, f, AV_HWFRAME_MAP_READ | AV_HWFRAME_MAP_DIRECT);
    if (r >= 0 && (!t->sw->buf[0] || t->sw->width != f->width || t->sw->height != f->height ||
                   t->sw->format != map->format)) {
        av_frame_unref(t->sw);
        t->sw->format = map->format;
        t->sw->width = f->width;
        t->sw->height = f->height;
        r = av_frame_get_buffer(t->sw, 64);
    }
    if (r >= 0)
        av_image_copy_uc_from(t->sw->data, (const ptrdiff_t[4]){t->sw->linesize[0], t->sw->linesize[1], t->sw->linesize[2], t->sw->linesize[3]},
                              (const uint8_t **)map->data,
                              (const ptrdiff_t[4]){map->linesize[0], map->linesize[1], map->linesize[2], map->linesize[3]},
                              map->format, f->width, f->height);
    av_frame_free(&map);
    return r < 0 ? r : 0;
}

/* Decoding (and tone mapping) done before the screen reads the surface. */
static void va_sync(tav *t, const AVFrame *f, int i) {
    VADisplay dpy = ((AVVAAPIDeviceContext *)((AVHWFramesContext *)f->hw_frames_ctx->data)->device_ctx->hwctx)->display;
    vaSyncSurface(dpy, (VASurfaceID)t->gid[i]);
}

/* The PC GPUs: Intel's iHD, Mesa's radeonsi, nvidia-vaapi-driver. */
static const struct hw_backend va_backend = {
    .name = "VA-API",
    .device = AV_HWDEVICE_TYPE_VAAPI,
    .format = AV_PIX_FMT_VAAPI,
    .describe = va_describe,
    .download = va_download,
    .export_surface = plane_surface_va,
    .sync = va_sync,
    .tone_blocker = va_tone_blocker,
    .tone_map = vpp_tone_map,
    .release = vpp_free,
    .shader_imports = 1,
};
#endif

/* The decoders that give DMA-BUFs through FFmpeg's DRM device: the
 * Raspberry Pis' V4L2 request decoder (decision 0045), which finds its own
 * V4L2 device. Its frames are done when handed out; FFmpeg's copy turns
 * their SAND layout into planar YUV. No tone mapping of its own: the
 * shell's shader does it, on the frames as they are. */
static void drm_describe(tav *t, char *out, int len) {
    snprintf(out, len, "V4L2 request API (%s)", t->vdec->codec->name);
}

static const struct hw_backend drm_backend = {
    .name = "DRM-PRIME",
    .device = AV_HWDEVICE_TYPE_DRM,
    .format = AV_PIX_FMT_DRM_PRIME,
    .describe = drm_describe,
    .export_surface = plane_surface_drm,
    .shader_imports = 1,
};

/* A stateful V4L2 memory-to-memory decoder (decision 0053): the Raspberry
 * Pi 3's firmware decoder (bcm2835-codec), through Raspberry Pi's FFmpeg,
 * which opens its own V4L2 device and DRM context (no device of ours). Its
 * frames are DMA-BUFs in linear NV12 (open_m2m), each back in the
 * decoder's queue once let go of: done when handed out, as the request
 * API's. */
static void m2m_describe(tav *t, char *out, int len) {
    snprintf(out, len, "V4L2 M2M (%s)", t->vdec->codec->name);
}

static const struct hw_backend m2m_backend = {
    .name = "V4L2 M2M",
    .device = AV_HWDEVICE_TYPE_DRM,
    .format = AV_PIX_FMT_DRM_PRIME,
    .describe = m2m_describe,
    .export_surface = plane_surface_drm,
    .shader_imports = 1,
};

/* HDR frame `f` for an SDR screen: 0 if the decoding hardware tone-maps it
 * (so it can go on a plane), else 1 and why it can't. */
static int gpu_tone_blocker(tav *t, const AVFrame *f, int transfer, char *why, int whylen) {
    if (!t->be->tone_blocker) {
        snprintf(why, whylen, "HDR tone-mapped by the CPU (the decoder can't)");
        return 1;
    }
    return t->be->tone_blocker(t, f, transfer, why, whylen);
}

void tav_set_shell_tone_map(tav *t, int on) { t->shell_tone_map = on; }

static size_t align_up(size_t v, size_t a) {
    return (v + a - 1) & ~(a - 1);
}

static int has_plane_format(const tav *t, uint32_t fourcc) {
    for (int i = 0; i < t->n_plane_formats; i++)
        if (t->plane_formats[i] == fourcc)
            return 1;
    return 0;
}

/* Best DRM fourcc for putting software-decoded frame `f` on a display
 * plane (or into the shell's GPU shader for HDR tone mapping); 0 if not
 * supported on this display. */
static uint32_t sw_plane_fourcc(tav *t, const AVFrame *f) {
    if (!t->plane_card[0] || !t->n_plane_formats || t->sw_plane_failed || !f || !f->width || !f->height)
        return 0;
    int transfer = frame_transfer(t, f);
    int to_shell = transfer && transfer != t->out_transfer;
    if (to_shell && (!t->shell_tone_map || t->out_transfer))
        return 0;
    switch (f->format) {
    case AV_PIX_FMT_YUV420P:
    case AV_PIX_FMT_YUVJ420P:
        if (to_shell || has_plane_format(t, FOURCC_YU12))
            return FOURCC_YU12;
        if (has_plane_format(t, FOURCC_NV12))
            return FOURCC_NV12;
        return 0;
    case AV_PIX_FMT_NV12:
        if (to_shell || has_plane_format(t, FOURCC_NV12))
            return FOURCC_NV12;
        return 0;
    case AV_PIX_FMT_YUV420P10LE:
        if (to_shell || has_plane_format(t, FOURCC_S010))
            return FOURCC_S010;
        if (has_plane_format(t, FOURCC_P010))
            return FOURCC_P010;
        return 0;
    case AV_PIX_FMT_P010LE:
        if (to_shell || has_plane_format(t, FOURCC_P010))
            return FOURCC_P010;
        return 0;
    default:
        return 0;
    }
}

static int sw_plane_fail(tav *t, char *why, int whylen, const char *fmt, ...) {
    va_list ap;
    va_start(ap, fmt);
    vsnprintf(t->sw_plane_why, sizeof t->sw_plane_why, fmt, ap);
    va_end(ap);
    t->sw_plane_failed = 1;
    snprintf(why, whylen, "%s", t->sw_plane_why);
    return -1;
}

static int sw_buf_alloc(tav *t, int hold, char *why, int whylen) {
    if (t->ngsurf >= TAV_MAX_SURFACES)
        return sw_plane_fail(t, why, whylen, "more than %d plane surfaces", TAV_MAX_SURFACES);
    if (t->plane_fd < 0) {
        t->plane_fd = open(t->plane_card, O_RDWR | O_CLOEXEC);
        if (t->plane_fd < 0)
            return sw_plane_fail(t, why, whylen, "can't open %s: %s", t->plane_card, strerror(errno));
    }
    int is10 = t->sw_fourcc == FOURCC_S010 || t->sw_fourcc == FOURCC_P010;
    int is3 = t->sw_fourcc == FOURCC_YU12 || t->sw_fourcc == FOURCC_S010;
    uint32_t bpp = is10 ? 16 : 8;
    /* Keep luma pitch a multiple of 128 bytes so chroma pitch (y_pitch / 2
     * for 3-plane formats) stays at least 64-byte aligned for KMS and GL. */
    uint32_t dumb_w = (uint32_t)align_up((size_t)t->sw_w, is3 && !is10 ? 128 : 64);
    size_t row_bytes = (size_t)dumb_w * (bpp / 8);
    uint32_t extra_rows = (uint32_t)((8192 + row_bytes - 1) / row_bytes + 4);
    struct drm_mode_create_dumb create = {
        .width = dumb_w,
        .height = (uint32_t)(t->sw_h + t->sw_h / 2) + extra_rows,
        .bpp = bpp,
    };
    if (xioctl(t->plane_fd, DRM_IOCTL_MODE_CREATE_DUMB, &create) < 0)
        return sw_plane_fail(t, why, whylen, "dumb buffer %dx%d failed: %s", t->sw_w, t->sw_h, strerror(errno));

    uint32_t y_pitch = create.pitch;
    uint32_t c_pitch = is3 ? y_pitch / 2 : y_pitch;
    size_t u_off = align_up((size_t)y_pitch * t->sw_h, 4096);
    size_t v_off = is3 ? align_up(u_off + (size_t)c_pitch * (t->sw_h / 2), 4096) : 0;
    size_t need = is3 ? v_off + (size_t)c_pitch * (t->sw_h / 2) : u_off + (size_t)c_pitch * (t->sw_h / 2);
    if ((is3 && (y_pitch & 1)) || need > create.size || u_off > UINT32_MAX || v_off > UINT32_MAX) {
        struct drm_mode_destroy_dumb d = {.handle = create.handle};
        xioctl(t->plane_fd, DRM_IOCTL_MODE_DESTROY_DUMB, &d);
        return sw_plane_fail(t, why, whylen, "dumb buffer layout too small (%llu < %zu)", (unsigned long long)create.size, need);
    }

    struct drm_prime_handle prime = {
        .handle = create.handle,
        .flags = DRM_CLOEXEC | DRM_RDWR,
        .fd = -1,
    };
    if (xioctl(t->plane_fd, DRM_IOCTL_PRIME_HANDLE_TO_FD, &prime) < 0 || prime.fd < 0) {
        struct drm_mode_destroy_dumb d = {.handle = create.handle};
        xioctl(t->plane_fd, DRM_IOCTL_MODE_DESTROY_DUMB, &d);
        return sw_plane_fail(t, why, whylen, "can't export dumb buffer: %s", strerror(errno));
    }

    struct drm_mode_map_dumb map_req = {.handle = create.handle};
    void *map = MAP_FAILED;
    if (xioctl(t->plane_fd, DRM_IOCTL_MODE_MAP_DUMB, &map_req) == 0)
        map = mmap(NULL, (size_t)create.size, PROT_READ | PROT_WRITE, MAP_SHARED, t->plane_fd, (off_t)map_req.offset);
    if (map == MAP_FAILED) {
        int err = errno;
        close(prime.fd);
        struct drm_mode_destroy_dumb d = {.handle = create.handle};
        xioctl(t->plane_fd, DRM_IOCTL_MODE_DESTROY_DUMB, &d);
        return sw_plane_fail(t, why, whylen, "can't map dumb buffer: %s", strerror(err));
    }

    int idx = t->ngsurf++;
    tav_surface *s = &t->gsurf[idx];
    memset(s, 0, sizeof *s);
    s->width = (uint32_t)t->sw_w;
    s->height = (uint32_t)t->sw_h;
    s->fourcc = t->sw_fourcc;
    s->modifier = 0; /* DRM_FORMAT_MOD_LINEAR */
    s->planes = is3 ? 3 : 2;
    s->fd[0] = prime.fd;
    s->fd[1] = prime.fd;
    s->fd[2] = is3 ? prime.fd : -1;
    s->fd[3] = -1;
    s->offset[0] = 0;
    s->pitch[0] = y_pitch;
    s->offset[1] = (uint32_t)u_off;
    s->pitch[1] = c_pitch;
    if (is3) {
        s->offset[2] = (uint32_t)v_off;
        s->pitch[2] = c_pitch;
    }
    t->sw_bufs[hold].idx = idx;
    t->sw_bufs[hold].handle = create.handle;
    t->sw_bufs[hold].map = (uint8_t *)map;
    t->sw_bufs[hold].map_size = (size_t)create.size;
    return idx;
}

static void copy_plane(uint8_t *dst, uint32_t dst_pitch, const uint8_t *src, int src_stride,
                       int row_bytes, int rows, int pad_x, int pad_y, int elem_bytes) {
    if (src_stride == (int)dst_pitch && src_stride > 0 && !pad_x && !pad_y) {
        memcpy(dst, src, (size_t)dst_pitch * rows);
        return;
    }
    for (int y = 0; y < rows; y++) {
        uint8_t *d = dst + (size_t)y * dst_pitch;
        memcpy(d, src + (ptrdiff_t)y * src_stride, (size_t)row_bytes);
        if (pad_x && row_bytes >= elem_bytes)
            memcpy(d + row_bytes, d + row_bytes - elem_bytes, (size_t)elem_bytes);
    }
    if (pad_y && rows > 0)
        memcpy(dst + (size_t)rows * dst_pitch, dst + (size_t)(rows - 1) * dst_pitch,
               (size_t)row_bytes + (pad_x ? (size_t)elem_bytes : 0));
}

static void sw_copy_frame(const AVFrame *f, uint8_t *map, const tav_surface *s) {
    struct dma_buf_sync sync = {.flags = DMA_BUF_SYNC_START | DMA_BUF_SYNC_WRITE};
    xioctl(s->fd[0], DMA_BUF_IOCTL_SYNC, &sync);
    int w = f->width, h = f->height;
    int cw = (w + 1) / 2, ch = (h + 1) / 2;
    int pad_x = (int)s->width - w;
    int pad_y = (int)s->height - h;
    uint8_t *y_dst = map + s->offset[0];
    uint8_t *c1_dst = map + s->offset[1];
    uint8_t *c2_dst = s->planes > 2 ? map + s->offset[2] : NULL;
    switch (s->fourcc) {
    case FOURCC_YU12:
        copy_plane(y_dst, s->pitch[0], f->data[0], f->linesize[0], w, h, pad_x, pad_y, 1);
        copy_plane(c1_dst, s->pitch[1], f->data[1], f->linesize[1], cw, ch, 0, 0, 1);
        copy_plane(c2_dst, s->pitch[2], f->data[2], f->linesize[2], cw, ch, 0, 0, 1);
        break;
    case FOURCC_S010:
        copy_plane(y_dst, s->pitch[0], f->data[0], f->linesize[0], w * 2, h, pad_x, pad_y, 2);
        copy_plane(c1_dst, s->pitch[1], f->data[1], f->linesize[1], cw * 2, ch, 0, 0, 2);
        copy_plane(c2_dst, s->pitch[2], f->data[2], f->linesize[2], cw * 2, ch, 0, 0, 2);
        break;
    case FOURCC_NV12:
        copy_plane(y_dst, s->pitch[0], f->data[0], f->linesize[0], w, h, pad_x, pad_y, 1);
        if (f->format == AV_PIX_FMT_NV12) {
            copy_plane(c1_dst, s->pitch[1], f->data[1], f->linesize[1], cw * 2, ch, 0, 0, 2);
        } else {
            for (int y = 0; y < ch; y++) {
                uint8_t *d = c1_dst + (size_t)y * s->pitch[1];
                const uint8_t *u = f->data[1] + (ptrdiff_t)y * f->linesize[1];
                const uint8_t *v = f->data[2] + (ptrdiff_t)y * f->linesize[2];
                for (int x = 0; x < cw; x++) {
                    d[x * 2] = u[x];
                    d[x * 2 + 1] = v[x];
                }
            }
        }
        break;
    case FOURCC_P010:
        if (f->format == AV_PIX_FMT_P010LE) {
            copy_plane(y_dst, s->pitch[0], f->data[0], f->linesize[0], w * 2, h, pad_x, pad_y, 2);
            copy_plane(c1_dst, s->pitch[1], f->data[1], f->linesize[1], cw * 4, ch, 0, 0, 4);
        } else {
            for (int y = 0; y < h; y++) {
                uint16_t *d = (uint16_t *)(y_dst + (size_t)y * s->pitch[0]);
                const uint16_t *src = (const uint16_t *)(f->data[0] + (ptrdiff_t)y * f->linesize[0]);
                for (int x = 0; x < w; x++)
                    d[x] = (uint16_t)(src[x] << 6);
                if (pad_x && w > 0)
                    d[w] = d[w - 1];
            }
            if (pad_y && h > 0)
                memcpy(y_dst + (size_t)h * s->pitch[0], y_dst + (size_t)(h - 1) * s->pitch[0], (size_t)(w + pad_x) * 2);
            for (int y = 0; y < ch; y++) {
                uint16_t *d = (uint16_t *)(c1_dst + (size_t)y * s->pitch[1]);
                const uint16_t *u = (const uint16_t *)(f->data[1] + (ptrdiff_t)y * f->linesize[1]);
                const uint16_t *v = (const uint16_t *)(f->data[2] + (ptrdiff_t)y * f->linesize[2]);
                for (int x = 0; x < cw; x++) {
                    d[x * 2] = (uint16_t)(u[x] << 6);
                    d[x * 2 + 1] = (uint16_t)(v[x] << 6);
                }
            }
        }
        break;
    }
    sync.flags = DMA_BUF_SYNC_END | DMA_BUF_SYNC_WRITE;
    xioctl(s->fd[0], DMA_BUF_IOCTL_SYNC, &sync);
}

static int sw_video_plane(tav *t, int hold, tav_plane_frame *pf, char *why, int whylen) {
    const AVFrame *f = t->vlast;
    uint32_t fourcc = sw_plane_fourcc(t, f);
    if (!fourcc) {
        if (t->sw_plane_failed && t->sw_plane_why[0])
            snprintf(why, whylen, "%s", t->sw_plane_why);
        else
            snprintf(why, whylen, "decoded in software");
        return 0;
    }
    int bw = (f->width + 1) & ~1;
    int bh = (f->height + 1) & ~1;
    if (t->gpool || t->sw_w != bw || t->sw_h != bh || t->sw_fourcc != fourcc) {
        gsurf_clear(t);
        t->sw_w = bw;
        t->sw_h = bh;
        t->sw_fourcc = fourcc;
    }
    int idx = t->sw_bufs[hold].idx;
    if (idx < 0) {
        idx = sw_buf_alloc(t, hold, why, whylen);
        if (idx < 0)
            return 0;
    }
    if (t->held[hold])
        av_frame_unref(t->held[hold]);
    sw_copy_frame(f, t->sw_bufs[hold].map, &t->gsurf[idx]);
    memset(pf, 0, sizeof *pf);
    pf->surface = idx;
    pf->src_x = (int)f->crop_left;
    pf->src_y = (int)f->crop_top;
    pf->src_w = f->width - (int)(f->crop_left + f->crop_right);
    pf->src_h = f->height - (int)(f->crop_top + f->crop_bottom);
    fit_picture(t, f, &pf->dst_x, &pf->dst_y, &pf->dst_w, &pf->dst_h);
    int transfer = frame_transfer(t, f);
    pf->encoding = frame_encoding(f, transfer);
    pf->full_range = f->color_range == AVCOL_RANGE_JPEG || f->format == AV_PIX_FMT_YUVJ420P;
    if (transfer && transfer != t->out_transfer) {
        pf->transfer = transfer;
        pf->tone = tone_profile(t);
        pf->peak = transfer == TONE_HLG ? 1000 : content_peak(t, f);
        snprintf(t->tone_desc, sizeof t->tone_desc, "%s · %s peak %.0f nits, by the shell's GPU",
                 tone_names[tone_profile(t)], transfer == TONE_HLG ? "HLG" : "PQ", pf->peak);
    } else {
        t->tone_desc[0] = 0;
    }
    return 1;
}

int tav_plane_needs_drain(tav *t) {
    const AVFrame *f = t->vlast;
    if (!f || !f->width || !f->height || hw_frame(t, f))
        return 0;
    uint32_t fourcc = sw_plane_fourcc(t, f);
    if (!fourcc)
        return 0;
    int bw = (f->width + 1) & ~1;
    int bh = (f->height + 1) & ~1;
    return t->ngsurf > 0 && (t->gpool != NULL || t->sw_w != bw || t->sw_h != bh || t->sw_fourcc != fourcc);
}

int tav_plane_blocker(tav *t, char *why, int whylen) {
    const AVFrame *f = t->vlast;
    if (!hw_frame(t, f) || !f->hw_frames_ctx) {
        if (sw_plane_fourcc(t, f)) {
            why[0] = 0;
            return 0;
        }
        if (t->sw_plane_failed && t->sw_plane_why[0])
            snprintf(why, whylen, "%s", t->sw_plane_why);
        else
            snprintf(why, whylen, "decoded in software");
        return 1;
    }
    int transfer = frame_transfer(t, f);
    if (transfer && transfer != t->out_transfer) {
        /* The GPU's video processing first (its frames can go on a
         * plane); else the shell's shader, on an SDR screen. */
        if (gpu_tone_blocker(t, f, transfer, why, whylen) == 0)
            return 0;
        if (shell_can_tone_map(t)) {
            why[0] = 0;
            return 0;
        }
        /* The shader can't import these surfaces: copied out, they still
         * go to it (tav_video_ex). */
        if (shell_tone_maps_pixels(t))
            snprintf(why, whylen, "copied out of the decoder for the shell's GPU to tone-map (it can't import its frames)");
        return 1;
    }
    return 0;
}

void tav_plane_release_one(tav *t, int hold) {
    if (hold >= 0 && hold < TAV_MAX_HELD)
        av_frame_free(&t->held[hold]);
}

int tav_video_plane(tav *t, int hold, tav_plane_frame *pf, char *why, int whylen) {
    AVFrame *f = t->vlast;
    if (!f->width || !t->out_w)
        return AVERROR(EINVAL);
    if (hold < 0 || hold >= TAV_MAX_HELD)
        return AVERROR(EINVAL);
    if (tav_plane_blocker(t, why, whylen))
        return 0;
    if (!hw_frame(t, f) || !f->hw_frames_ctx)
        return sw_video_plane(t, hold, pf, why, whylen);
    int transfer = frame_transfer(t, f);
    /* HDR for an SDR screen: tone-mapped by the GPU into a surface of its
     * own, which goes on the plane instead (NV12, BT.709). */
    const AVFrame *dec = f;
    AVFrame *mapped = NULL;
    double peak = 0;
    /* HDR the shell tone-maps: the frame as it is. */
    int to_shell = 0;
    if (transfer && transfer != t->out_transfer) {
        peak = content_peak(t, f);
        char vwhy[96];
        if (gpu_tone_blocker(t, f, transfer, vwhy, sizeof vwhy) == 0 &&
            (mapped = t->be->tone_map(t, f, peak, vwhy, sizeof vwhy)))
            f = mapped;
        else if (shell_can_tone_map(t))
            to_shell = 1;
        else {
            snprintf(why, whylen, "%s", vwhy);
            return 0;
        }
    }
    int i = t->be->export_surface(t, f, why, whylen);
    if (i < 0) {
        av_frame_free(&mapped);
        return 0;
    }
    if (t->be->sync)
        t->be->sync(t, f, i);
    if (!t->held[hold] && !(t->held[hold] = av_frame_alloc())) {
        av_frame_free(&mapped);
        return AVERROR(ENOMEM);
    }
    av_frame_unref(t->held[hold]);
    int r = av_frame_ref(t->held[hold], f);
    if (r >= 0)
        f = t->held[hold];
    av_frame_free(&mapped);
    if (r < 0)
        return r;
    memset(pf, 0, sizeof *pf);
    pf->surface = i;
    pf->src_x = (int)f->crop_left;
    pf->src_y = (int)f->crop_top;
    /* A GPU frame's right and bottom crop are off its size already (FFmpeg
     * does that for hardware frames); the left and top remain. */
    pf->src_w = f->width - (int)(f->crop_left + f->crop_right);
    pf->src_h = f->height - (int)(f->crop_top + f->crop_bottom);
    fit_picture(t, f, &pf->dst_x, &pf->dst_y, &pf->dst_w, &pf->dst_h);
    pf->encoding = frame_encoding(f, transfer);
    pf->full_range = f->color_range == AVCOL_RANGE_JPEG;
    t->last_sw_format = ((AVHWFramesContext *)dec->hw_frames_ctx->data)->sw_format;
    if (to_shell) {
        pf->transfer = transfer;
        pf->tone = tone_profile(t);
        pf->peak = transfer == TONE_HLG ? 1000 : peak;
        snprintf(t->tone_desc, sizeof t->tone_desc, "%s · %s peak %.0f nits, by the shell's GPU",
                 tone_names[tone_profile(t)], transfer == TONE_HLG ? "HLG" : "PQ", pf->peak);
    } else if (peak > 0)
        snprintf(t->tone_desc, sizeof t->tone_desc, "%s · PQ peak %.0f nits, on the GPU", tone_names[TONE_NATURAL], peak);
    else
        /* As it is: no tone mapping (the frames before may have had some,
         * converted while the TV was still in SDR). */
        t->tone_desc[0] = 0;
    return 1;
}

/* ------------------------------------------- subtitles as a layer ---- */

int64_t tav_subtitle_sig(tav *t) {
    if (t->si < 0 || t->vpts_us == AV_NOPTS_VALUE || !t->vlast->width || !t->out_w)
        return 0;
    int64_t pts = t->vpts_us;
    if (t->sbitmap && t->sdec) {
        bsubs_expire(t, pts);
        /* What shows: the subtitles started by now (each has its start). */
        uint64_t h = 1469598103934665603ull;
        int any = 0;
        for (int i = 0; i < t->nbsubs; i++) {
            if (t->bsubs[i].start_us > pts || !t->bsubs[i].sub.num_rects)
                continue;
            h = (h ^ (uint64_t)t->bsubs[i].start_us) * 1099511628211ull;
            h = (h ^ t->bsubs[i].sub.num_rects) * 1099511628211ull;
            any = 1;
        }
        return any ? (int64_t)(h | 1) : 0;
    }
    if (t->asst && t->assr) {
        int x0, y0, w, h;
        fit_picture(t, t->vlast, &x0, &y0, &w, &h);
        const AVFrame *f = t->vlast;
        int key[6] = {t->out_w, t->out_h, x0, y0, f->width, f->height};
        if (memcmp(key, t->ass_key, sizeof key)) {
            memcpy(t->ass_key, key, sizeof key);
            ass_set_frame_size(t->assr, t->out_w, t->out_h);
            ass_set_storage_size(t->assr, f->width, f->height);
            ass_set_margins(t->assr, y0, t->out_h - y0 - h, x0, t->out_w - x0 - w);
            ass_set_use_margins(t->assr, 1);
            t->ass_sig++;
        }
        int change = 0;
        t->ass_imgs = ass_render_frame(t->assr, t->asst, pts / 1000, &change);
        if (change)
            t->ass_sig++;
        return t->ass_imgs ? t->ass_sig : 0;
    }
    return 0;
}

int tav_subtitle_draw(tav *t, uint8_t *dst, int stride, int *y0, int *y1) {
    drawn_y0 = t->out_h;
    drawn_y1 = 0;
    /* In the HDR signal only while frames go in it as they are; over HDR
     * tone-mapped for an SDR screen (by the GPU's video processing or the
     * shell's shader), SDR as the picture. */
    int transfer = frame_transfer(t, t->vlast);
    if (transfer != t->out_transfer)
        transfer = 0;
    int drew = 0;
    if (t->sbitmap && t->sdec) {
        int x0, py0, w, h;
        fit_picture(t, t->vlast, &x0, &py0, &w, &h);
        drew = draw_bitmaps_to(t, dst, stride, t->vpts_us, x0, py0, w, h, transfer, 1);
    } else if (t->asst && t->assr) {
        /* The images tav_subtitle_sig had libass lay out. */
        for (ASS_Image *im = t->ass_imgs; im; im = im->next) {
            blend_ass(dst, stride, t->out_w, t->out_h, im, transfer, t->style_hdr_white, 1);
            drew = 1;
        }
    }
    *y0 = drew && drawn_y1 > drawn_y0 ? drawn_y0 : 0;
    *y1 = drew && drawn_y1 > drawn_y0 ? drawn_y1 : 0;
    return drew;
}

int tav_plane_surfaces(tav *t, const tav_surface **list, uint64_t *generation) {
    *list = t->gsurf;
    *generation = t->ggen;
    return t->ngsurf;
}

/* `n` pixels of `v` from `row` on. */
static void fill_px(uint32_t *row, int n, uint32_t v) {
    if (!v) {
        memset(row, 0, (size_t)n * 4);
        return;
    }
    for (int i = 0; i < n; i++)
        row[i] = v;
}

int tav_video(tav *t, uint8_t *dst, int stride) { return tav_video_ex(t, dst, stride, NULL); }

int tav_video_ex(tav *t, uint8_t *dst, int stride, tav_plane_frame *pf) {
    if (pf)
        memset(pf, 0, sizeof *pf);
    if (!t->vlast->width || !t->out_w)
        return -1;
    AVFrame *f = shown_frame(t);
    if (!f)
        return -1;
    int x0, y0, w, h;
    fit_picture(t, f, &x0, &y0, &w, &h);
    if (pf) {
        pf->dst_x = x0;
        pf->dst_y = y0;
        pf->dst_w = w;
        pf->dst_h = h;
    }
    int transfer = frame_transfer(t, f);
    /* In the TV's own HDR signal: as it is, 10-bit, straight from swscale.
     * HDR the shell tone-maps: Y'CbCr as it is, 10-bit (XV30). Other HDR:
     * RGB48 for the tone mapper. SDR: BGRX. */
    int deep = transfer && transfer == t->out_transfer;
    int packed = pf && transfer && !deep && shell_tone_maps_pixels(t);
    enum AVPixelFormat fmt = deep     ? AV_PIX_FMT_X2RGB10LE
                             : packed ? AV_PIX_FMT_XV30LE
                             : transfer ? AV_PIX_FMT_RGB48LE
                                        : AV_PIX_FMT_BGR0;
    struct SwsContext *sws = scaler(t, f, w, h, fmt);
    if (!sws)
        return -1;
    int full = f->color_range == AVCOL_RANGE_JPEG;
    /* Black: 0 in RGB; in XV30, Y at the range's black, Cb and Cr at 512. */
    uint32_t black = packed ? 512u | (full ? 0u : 64u) << 10 | 512u << 20 : 0;
    /* Black bars (top/bottom, left/right), once per output buffer while
     * the geometry and the bars' colour stay the same. */
    int bar_key[3] = {w, h, stride};
    if (memcmp(bar_key, t->bar_key, sizeof bar_key) || black != t->bar_black) {
        memcpy(t->bar_key, bar_key, sizeof bar_key);
        t->bar_black = black;
        t->nbarred = 0;
    }
    int barred = 0;
    for (int i = 0; i < t->nbarred; i++)
        barred |= t->barred[i] == dst;
    if (!barred) {
        for (int y = 0; y < t->out_h; y++) {
            uint32_t *row = (uint32_t *)(dst + (size_t)y * stride);
            if (y < y0 || y >= y0 + h) {
                fill_px(row, t->out_w, black);
            } else {
                fill_px(row, x0, black);
                fill_px(row + x0 + w, t->out_w - x0 - w, black);
            }
        }
        if (t->nbarred < (int)(sizeof t->barred / sizeof t->barred[0]))
            t->barred[t->nbarred++] = dst;
    }
    /* The picture, straight into `dst`: a frame that wraps it (no copy, no
     * free) so swscale's threaded frame API can write there. */
    AVFrame *out = av_frame_alloc();
    if (!out)
        return -1;
    uint8_t *pic = dst + (size_t)y0 * stride + (size_t)x0 * 4;
    out->width = w;
    out->height = h;
    if (transfer && !deep && !packed) {
        /* HDR on an SDR screen: RGB48 first, tone-mapped into `dst` below. */
        size_t need = (size_t)w * h * 6;
        if (need > t->hdr_size) {
            av_free(t->hdr_buf);
            t->hdr_buf = av_malloc(need);
            t->hdr_size = t->hdr_buf ? need : 0;
        }
        if (!t->tm)
            t->tm = tone_new();
        if (!t->hdr_buf || !t->tm) {
            av_frame_free(&out);
            return AVERROR(ENOMEM);
        }
        out->format = AV_PIX_FMT_RGB48LE;
        out->data[0] = (uint8_t *)t->hdr_buf;
        out->linesize[0] = w * 6;
    } else {
        out->format = fmt;
        out->data[0] = pic;
        out->linesize[0] = stride;
    }
    out->buf[0] = av_buffer_create(out->data[0], (size_t)out->linesize[0] * h, no_free, NULL, 0);
    int r = out->buf[0] ? sws_scale_frame(sws, out, f) : AVERROR(ENOMEM);
    av_frame_free(&out);
    if (r < 0)
        return r;
    if (packed) {
        /* The shell converts and tone-maps it; subtitles are its layer. */
        pf->encoding = frame_encoding(f, transfer);
        pf->full_range = full;
        pf->transfer = transfer;
        pf->tone = tone_profile(t);
        pf->peak = transfer == TONE_HLG ? 1000 : content_peak(t, f);
        snprintf(t->tone_desc, sizeof t->tone_desc, "%s · %s peak %.0f nits, by the shell's GPU",
                 tone_names[pf->tone], transfer == TONE_HLG ? "HLG" : "PQ", pf->peak);
        return 0;
    }
    if (deep) {
        t->tone_desc[0] = 0;
    } else if (transfer) {
        int profile = tone_profile(t);
        double peak = transfer == TONE_HLG ? 1000 : content_peak(t, f);
        int bt2020 = f->color_primaries == AVCOL_PRI_BT2020 ||
                     (f->color_primaries == AVCOL_PRI_UNSPECIFIED && t->fmt->streams[t->vi]->codecpar->color_primaries != AVCOL_PRI_BT709);
        tone_setup(t->tm, profile, transfer, peak, bt2020);
        tone_apply(t->tm, t->hdr_buf, w * 3, pic, stride, w, h);
        snprintf(t->tone_desc, sizeof t->tone_desc, "%s · %s peak %.0f nits", tone_names[profile], transfer == TONE_HLG ? "HLG" : "PQ", peak);
    } else {
        t->tone_desc[0] = 0;
    }
    /* Subtitles over the picture. Where they were drawn (the bars too),
     * this buffer must be cleaned next time it is used. */
    int drew = 0;
    if (t->si >= 0 && t->vpts_us != AV_NOPTS_VALUE) {
        if (t->sbitmap && t->sdec)
            drew = draw_bitmaps(t, dst, stride, t->vpts_us, x0, y0, w, h, deep ? transfer : 0);
        else if (t->asst && t->assr)
            drew = draw_ass(t, dst, stride, t->vpts_us, x0, y0, w, h, deep ? transfer : 0);
    }
    if (drew) {
        for (int i = 0; i < t->nbarred; i++)
            if (t->barred[i] == dst)
                t->barred[i] = t->barred[--t->nbarred];
    }
    return 0;
}

int tav_audio(tav *t, const void **data) {
    if (t->spdif) {
        /* Whole frames of bursts; a part frame waits for the next. */
        size_t fb = (size_t)t->pt_ch * 2, n = t->iec_len / fb;
        if (n * fb > t->abuf_size) {
            av_free(t->abuf);
            t->abuf = av_malloc(n * fb);
            t->abuf_size = t->abuf ? n * fb : 0;
            if (!t->abuf)
                return AVERROR(ENOMEM);
        }
        memcpy(t->abuf, t->iec, n * fb);
        memmove(t->iec, t->iec + n * fb, t->iec_len - n * fb);
        t->iec_len -= n * fb;
        /* All taken: the next packet starts the next burst. */
        if (!t->iec_len)
            t->iec_pts_pending = 1;
        *data = t->abuf;
        return (int)n;
    }
    if (!t->swr)
        return -1;
    int max = swr_get_out_samples(t->swr, t->frame->nb_samples);
    size_t bytes = t->out_bits / 8, need = (size_t)max * t->out_ch * bytes;
    if (need > t->abuf_size) {
        av_free(t->abuf);
        t->abuf = av_malloc(need);
        t->abuf_size = t->abuf ? need : 0;
        if (!t->abuf)
            return AVERROR(ENOMEM);
    }
    uint8_t *out[1] = {t->abuf};
    int n = swr_convert(t->swr, out, max, (const uint8_t **)t->frame->extended_data, t->frame->nb_samples);
    av_frame_unref(t->frame);
    if (n < 0)
        return n;
    if (t->out_ch >= 6 && bytes == 2) {
        int16_t *s = (int16_t *)t->abuf, tmp[8];
        for (int i = 0; i < n; i++, s += t->out_ch) {
            for (int c = 0; c < t->out_ch; c++)
                tmp[c] = s[t->perm[c]];
            memcpy(s, tmp, (size_t)t->out_ch * 2);
        }
    } else if (t->out_ch >= 6) {
        int32_t *s = (int32_t *)t->abuf, tmp[8];
        for (int i = 0; i < n; i++, s += t->out_ch) {
            for (int c = 0; c < t->out_ch; c++)
                tmp[c] = s[t->perm[c]];
            memcpy(s, tmp, (size_t)t->out_ch * 4);
        }
    }
    *data = t->abuf;
    return n;
}

/* MPEG-TS and MPEG-PS have no index: libavformat seeks them by bisecting
 * on timestamps, to just before `ts` but not to a keyframe, so the video
 * after it can't be decoded until the next one (past the end, near it).
 * Look back from `ts` (1 s, then further) for the last video keyframe at or
 * before it, and seek to its bytes. <0 if none was found. */
static int seek_keyframe_unindexed(tav *t, int64_t ts) {
    int64_t found = -1;
    for (int64_t back = 1000000; back <= 16000000 && found < 0; back *= 2) {
        int64_t at = ts - back;
        if (avformat_seek_file(t->fmt, -1, INT64_MIN, at, at, 0) < 0)
            return -1;
        for (int n = 0; n < 100000 && av_read_frame(t->fmt, t->pkt) >= 0; n++) {
            int video = t->pkt->stream_index == t->vi;
            int64_t pts = video ? to_us(t, t->vi, t->pkt->pts != AV_NOPTS_VALUE ? t->pkt->pts : t->pkt->dts) : 0;
            int key = video && (t->pkt->flags & AV_PKT_FLAG_KEY) && t->pkt->pos >= 0;
            int64_t pos = t->pkt->pos;
            av_packet_unref(t->pkt);
            if (!video || pts == AV_NOPTS_VALUE)
                continue;
            if (pts + t->start_us > ts)
                break;
            if (key)
                found = pos;
        }
        if (at <= t->start_us)
            break;
    }
    if (found < 0)
        return -1;
    return avformat_seek_file(t->fmt, -1, found, found, found, AVSEEK_FLAG_BYTE);
}

int tav_seek(tav *t, int64_t us) {
    /* Times handed out are from the file's start; the demuxer's are not. */
    int64_t ts = us + t->start_us;
    int r = -1;
    if (t->synth)
        r = avformat_seek_file(t->fmt, -1, INT64_MIN, 0, 0, AVSEEK_FLAG_BYTE);
    else if (t->vi >= 0 && (t->fmt->iformat->flags & AVFMT_TS_DISCONT))
        r = seek_keyframe_unindexed(t, ts);
    if (r < 0 && !t->synth)
        r = avformat_seek_file(t->fmt, -1, INT64_MIN, ts, ts, 0);
    if (r < 0)
        return r;
    after_seek(t, us);
    return 0;
}

/* Read from byte `pos` on (a live channel kept by the player, whose bytes
 * have no index): decoding starts again at the next keyframe; nothing is
 * skipped to reach a time. */
int tav_seek_byte(tav *t, int64_t pos) {
    /* Not avformat_seek_file: its byte seek stays within the size, which a
     * live stream doesn't have. The same, done here. */
    if (t->fmt->iformat->flags & AVFMT_NO_BYTE_SEEK)
        return AVERROR(ENOSYS);
    avformat_flush(t->fmt);
    int64_t r = avio_seek(t->fmt->pb, pos, SEEK_SET);
    if (r < 0)
        return (int)r;
    t->fmt->io_repositioned = 1;
    after_seek(t, AV_NOPTS_VALUE);
    if (t->vdec && !t->synth)
        t->vdec->skip_frame = AVDISCARD_DEFAULT;
    return 0;
}

/* The decoders start afresh after a seek to `us` (AV_NOPTS_VALUE: no
 * target time). */
static void after_seek(tav *t, int64_t us) {
    t->synth_n = 0;
    if (t->vdec && t->synth) {
        avcodec_flush_buffers(t->vdec);
        t->vdec->skip_frame = AVDISCARD_DEFAULT;
        t->skip_until = AV_NOPTS_VALUE;
    } else if (t->vdec) {
        avcodec_flush_buffers(t->vdec);
        /* Frames before the target are decoded only to get there: those
         * nothing refers to are skipped until near it (preroll_packet).
         * The in-loop filter isn't skipped: reference frames decoded
         * without it would leave their errors in the frames shown. */
        t->vdec->skip_frame = AVDISCARD_NONREF;
        t->skip_until = us;
    }
    if (t->adec)
        avcodec_flush_buffers(t->adec);
    if (t->swr) {
        /* Drop what was buffered for the old position. */
        swr_close(t->swr);
        swr_init(t->swr);
    }
    if (t->spdif)
        pt_open(t); /* a new burst sequence from here */
    if (t->sdec) {
        avcodec_flush_buffers(t->sdec);
        bsubs_clear(t);
        /* Events of an embedded track come back with the packets; a file's
         * are all loaded already. */
        if (t->asst)
            ass_flush_events(t->asst);
    }
    av_frame_unref(t->vlast);
    t->vpts_us = t->apts_us = AV_NOPTS_VALUE;
    t->eof_sent = 0;
}

/* ----------------------------------------------------------- tracks ---- */

static void ass_quiet(int level, const char *fmt, va_list va, void *data) {
    (void)level;
    (void)fmt;
    (void)va;
    (void)data;
}

void tav_set_subtitle_font(tav *t, const char *path) {
    snprintf(t->font, sizeof t->font, "%s", path ? path : "");
}

/* The viewer's look on the renderer, for the track shown. libass's style
 * values are in a 288-line script's units, as FFmpeg's plain text headers
 * are; its colours are 0xRRGGBBAA with AA the transparency. */
static void apply_style(tav *t) {
    if (!t->assr)
        return;
    ass_set_font_scale(t->assr, t->style_scale > 0 ? t->style_scale : 1.0);
    if (t->sub_authored || !t->style_scale) {
        ass_set_selective_style_override_enabled(t->assr, 0);
    } else {
        /* A whole style, as libass copies and reads it (its strings too),
         * though only the colours and the border are taken. */
        ASS_Style s;
        memset(&s, 0, sizeof s);
        s.Name = (char *)"Default";
        s.FontName = (char *)"sans-serif";
        s.FontSize = 16;
        s.ScaleX = 1.0;
        s.ScaleY = 1.0;
        s.Alignment = 2;
        s.Encoding = 1;
        s.PrimaryColour = t->style_rgb << 8;
        s.SecondaryColour = t->style_rgb << 8;
        switch (t->style_background) {
        case TAV_SUB_SHADOW:
            s.BorderStyle = 1;
            s.Outline = 0;
            s.Shadow = 2;
            s.OutlineColour = 0x000000ff;
            s.BackColour = 0x00000060;
            break;
        case TAV_SUB_BOX_SEMI:
        case TAV_SUB_BOX:
            /* One box behind the whole subtitle, in the back colour, `Outline`
             * around the text (libass's BorderStyle 4). BorderStyle 3 draws a
             * box per line: they overlap between lines, darker there. */
            s.BorderStyle = 4;
            s.Outline = 3;
            s.Shadow = 0;
            s.OutlineColour = 0x000000ff;
            s.BackColour = t->style_background == TAV_SUB_BOX ? 0x00000000 : 0x00000060;
            break;
        default:
            s.BorderStyle = 1;
            s.Outline = 1.5;
            s.Shadow = 0;
            s.OutlineColour = 0x00000000;
            s.BackColour = 0x000000ff;
            break;
        }
        ass_set_selective_style_override(t->assr, &s);
        ass_set_selective_style_override_enabled(t->assr, ASS_OVERRIDE_BIT_COLORS | ASS_OVERRIDE_BIT_BORDER);
    }
    /* What was drawn is redrawn. */
    t->ass_sig++;
}

void tav_set_subtitle_style(tav *t, double scale, uint32_t rgb, int background) {
    t->style_scale = scale;
    t->style_rgb = rgb & 0xffffff;
    t->style_background = background;
    apply_style(t);
}

void tav_set_subtitle_hdr_white(tav *t, double nits) {
    t->style_hdr_white = nits;
    /* What was drawn is redrawn. */
    t->ass_sig++;
}

void tav_set_stream_language(tav *t, int id, const char *lang) {
    for (unsigned i = 0; i < t->fmt->nb_streams; i++)
        if (t->fmt->streams[i]->id == id)
            av_dict_set(&t->fmt->streams[i]->metadata, "language", lang, 0);
}

void tav_set_duration(tav *t, int64_t us) {
    if (us > 0)
        t->fmt->duration = us;
}

void tav_set_dvd_palette(tav *t, const uint32_t palette[16]) {
    /* The DVD subtitle decoder reads its colours from the extradata, as
     * in a VobSub .idx file. */
    char text[16 * 8 + 16] = "palette:";
    for (int i = 0; i < 16; i++)
        snprintf(text + strlen(text), sizeof text - strlen(text), "%s %06x", i ? "," : "", palette[i] & 0xffffff);
    size_t len = strlen(text);
    for (unsigned i = 0; i < t->fmt->nb_streams; i++) {
        AVCodecParameters *p = t->fmt->streams[i]->codecpar;
        if (p->codec_id != AV_CODEC_ID_DVD_SUBTITLE)
            continue;
        av_freep(&p->extradata);
        p->extradata_size = 0;
        if (!(p->extradata = av_mallocz(len + 1 + AV_INPUT_BUFFER_PADDING_SIZE)))
            continue;
        memcpy(p->extradata, text, len + 1);
        p->extradata_size = (int)len;
    }
}

/* libass, made on first use: the default font, and the fonts the file
 * carries (Matroska attachments) for styled subtitles. */
static int ensure_ass(tav *t) {
    if (t->assr)
        return 0;
    if (!t->ass && !(t->ass = ass_library_init()))
        return AVERROR(ENOMEM);
    ass_set_message_cb(t->ass, ass_quiet, NULL);
    ass_set_extract_fonts(t->ass, 1);
    for (unsigned i = 0; i < t->fmt->nb_streams; i++) {
        AVStream *st = t->fmt->streams[i];
        if (st->codecpar->codec_type != AVMEDIA_TYPE_ATTACHMENT || !st->codecpar->extradata_size)
            continue;
        AVDictionaryEntry *name = av_dict_get(st->metadata, "filename", NULL, 0);
        ass_add_font(t->ass, name ? name->value : "attachment", (const char *)st->codecpar->extradata,
                     st->codecpar->extradata_size);
    }
    if (!(t->assr = ass_renderer_init(t->ass)))
        return AVERROR(ENOMEM);
    /* Without a font file (a desktop), the system's fonts. */
    ass_set_fonts(t->assr, t->font[0] ? t->font : NULL, "sans-serif",
                  t->font[0] ? ASS_FONTPROVIDER_NONE : ASS_FONTPROVIDER_AUTODETECT, NULL, 1);
    return 0;
}

int tav_tracks(tav *t, struct tav_track *out, int max) {
    int n = 0;
    for (unsigned i = 0; i < t->fmt->nb_streams && n < max; i++) {
        AVStream *st = t->fmt->streams[i];
        enum AVMediaType type = st->codecpar->codec_type;
        if (type != AVMEDIA_TYPE_AUDIO && type != AVMEDIA_TYPE_SUBTITLE)
            continue;
        struct tav_track *k = &out[n++];
        memset(k, 0, sizeof *k);
        k->id = (int)i;
        k->type = type == AVMEDIA_TYPE_AUDIO ? TAV_AUDIO : TAV_SUBTITLE;
        snprintf(k->codec, sizeof k->codec, "%s", avcodec_get_name(st->codecpar->codec_id));
        AVDictionaryEntry *e = av_dict_get(st->metadata, "language", NULL, 0);
        if (e)
            snprintf(k->lang, sizeof k->lang, "%s", e->value);
        if ((e = av_dict_get(st->metadata, "title", NULL, 0)))
            snprintf(k->title, sizeof k->title, "%s", e->value);
        k->channels = st->codecpar->ch_layout.nb_channels;
        k->is_default = !!(st->disposition & AV_DISPOSITION_DEFAULT);
        k->forced = !!(st->disposition & AV_DISPOSITION_FORCED);
        k->hearing_impaired = !!(st->disposition & AV_DISPOSITION_HEARING_IMPAIRED);
        const AVCodecDescriptor *d = avcodec_descriptor_get(st->codecpar->codec_id);
        k->bitmap = type == AVMEDIA_TYPE_SUBTITLE && d && (d->props & AV_CODEC_PROP_BITMAP_SUB);
    }
    for (int i = 0; i < t->next && n < max; i++) {
        if (t->ext[i].removed)
            continue;
        struct tav_track *k = &out[n++];
        memset(k, 0, sizeof *k);
        k->id = TAV_EXTERNAL + i;
        k->type = TAV_SUBTITLE;
        k->external = 1;
        k->forced = t->ext[i].forced;
        k->hearing_impaired = t->ext[i].hearing_impaired;
        snprintf(k->codec, sizeof k->codec, "%s", t->ext[i].codec);
        snprintf(k->lang, sizeof k->lang, "%s", t->ext[i].lang);
        snprintf(k->title, sizeof k->title, "%s", t->ext[i].title);
    }
    return n;
}

void tav_selected(tav *t, int *audio, int *subtitle) {
    *audio = t->ai;
    *subtitle = t->si;
}

int tav_select_audio(tav *t, int id) {
    if (id == t->ai)
        return 0;
    if (id < 0 || id >= (int)t->fmt->nb_streams || t->fmt->streams[id]->codecpar->codec_type != AVMEDIA_TYPE_AUDIO)
        return AVERROR(EINVAL);
    AVCodecContext *c = NULL;
    int r = open_decoder(t, id, &c, 0, NULL);
    if (r < 0)
        return r;
    avcodec_free_context(&t->adec);
    t->adec = c;
    /* Another stream: passthrough is decided again (tav_set_passthrough). */
    pt_close(t);
    t->pt_mode[0] = 0;
    if (t->ai >= 0)
        t->fmt->streams[t->ai]->discard = AVDISCARD_ALL;
    t->fmt->streams[id]->discard = AVDISCARD_DEFAULT;
    t->ai = id;
    /* Same output as before (the device is open for it). */
    if (t->swr && (r = tav_set_audio_output(t, t->out_rate, t->req_ch, t->out_bits)) < 0)
        return r;
    return 0;
}

int tav_select_subtitle(tav *t, int id) {
    sub_off(t);
    if (id < 0)
        return 0;
    if (id >= TAV_EXTERNAL) {
        int k = id - TAV_EXTERNAL;
        if (k >= t->next || t->ext[k].removed)
            return AVERROR(EINVAL);
        int r = ensure_ass(t);
        if (r < 0)
            return r;
        if (!(t->asst = ass_new_track(t->ass)))
            return AVERROR(ENOMEM);
        struct ext_sub *x = &t->ext[k];
        if (x->header)
            ass_process_codec_private(t->asst, x->header, x->header_size);
        for (int e = 0; e < x->nev; e++)
            ass_process_chunk(t->asst, x->ev[e].line, (int)strlen(x->ev[e].line), x->ev[e].start_ms, x->ev[e].dur_ms);
        t->sub_authored = !strcmp(x->codec, "ass") || !strcmp(x->codec, "ssa");
        apply_style(t);
        t->si = id;
        return 0;
    }
    if (id >= (int)t->fmt->nb_streams || t->fmt->streams[id]->codecpar->codec_type != AVMEDIA_TYPE_SUBTITLE)
        return AVERROR(EINVAL);
    AVStream *st = t->fmt->streams[id];
    const AVCodec *codec = avcodec_find_decoder(st->codecpar->codec_id);
    if (!codec)
        return AVERROR_DECODER_NOT_FOUND;
    AVCodecContext *c = avcodec_alloc_context3(codec);
    if (!c)
        return AVERROR(ENOMEM);
    int r = avcodec_parameters_to_context(c, st->codecpar);
    if (r >= 0) {
        c->pkt_timebase = st->time_base;
        r = avcodec_open2(c, codec, NULL);
    }
    if (r < 0) {
        avcodec_free_context(&c);
        return r;
    }
    t->sdec = c;
    t->sbitmap = !is_text_sub(c);
    if (!t->sbitmap) {
        if ((r = ensure_ass(t)) < 0 || !(t->asst = ass_new_track(t->ass))) {
            sub_off(t);
            return r < 0 ? r : AVERROR(ENOMEM);
        }
        if (c->subtitle_header)
            ass_process_codec_private(t->asst, (const char *)c->subtitle_header, c->subtitle_header_size);
        t->sub_authored = c->codec_id == AV_CODEC_ID_ASS || c->codec_id == AV_CODEC_ID_SSA;
        apply_style(t);
    }
    st->discard = AVDISCARD_DEFAULT;
    t->si = id;
    return 0;
}

int tav_add_subtitle_file(tav *t, const char *path, const char *lang, const char *title, char *err, int errlen) {
    return tav_add_subtitle(t, path, NULL, NULL, 0, lang, title, 0, 0, err, errlen);
}

int tav_add_subtitle(tav *t, const char *url, const struct tav_io *io, const char *format, int64_t offset_us,
                     const char *lang, const char *title, int forced, int hearing_impaired, char *err, int errlen) {
    AVFormatContext *f = NULL;
    AVIOContext *pb = NULL;
    AVCodecContext *c = NULL;
    AVPacket *pkt = av_packet_alloc();
    struct ext_sub x = {0};
    const AVInputFormat *ifmt = NULL;
    int r = pkt ? 0 : AVERROR(ENOMEM);
    if (r >= 0 && format && *format && !(ifmt = av_find_input_format(format)))
        r = AVERROR_DEMUXER_NOT_FOUND;
    if (r >= 0 && io)
        r = io_alloc(io, &f, &pb);
    if (r >= 0) {
        /* A subtitle file names nothing else to read (`io` sources already
         * allow no protocol at all). */
        AVDictionary *dict = NULL;
        if (!io)
            av_dict_set(&dict, "protocol_whitelist", "file", 0);
        r = avformat_open_input(&f, io ? NULL : url, ifmt, &dict);
        av_dict_free(&dict);
    }
    if (r < 0)
        goto done;
    if ((r = avformat_find_stream_info(f, NULL)) < 0)
        goto done;
    int idx = av_find_best_stream(f, AVMEDIA_TYPE_SUBTITLE, -1, -1, NULL, 0);
    if ((r = idx) < 0)
        goto done;
    AVStream *st = f->streams[idx];
    const AVCodec *codec = avcodec_find_decoder(st->codecpar->codec_id);
    if (!codec) {
        r = AVERROR_DECODER_NOT_FOUND;
        goto done;
    }
    if (!(c = avcodec_alloc_context3(codec))) {
        r = AVERROR(ENOMEM);
        goto done;
    }
    if ((r = avcodec_parameters_to_context(c, st->codecpar)) < 0)
        goto done;
    c->pkt_timebase = st->time_base;
    if ((r = avcodec_open2(c, codec, NULL)) < 0)
        goto done;
    if (!is_text_sub(c)) {
        r = AVERROR_PATCHWELCOME; /* picture subtitle files (.sup, .sub) */
        goto done;
    }
    snprintf(x.lang, sizeof x.lang, "%s", lang ? lang : "");
    snprintf(x.title, sizeof x.title, "%s", title ? title : "");
    snprintf(x.codec, sizeof x.codec, "%s", codec->name);
    x.forced = forced;
    x.hearing_impaired = hearing_impaired;
    if (c->subtitle_header && c->subtitle_header_size > 0) {
        x.header = malloc(c->subtitle_header_size);
        if (x.header) {
            memcpy(x.header, c->subtitle_header, c->subtitle_header_size);
            x.header_size = c->subtitle_header_size;
        }
    }
    while (av_read_frame(f, pkt) >= 0) {
        AVSubtitle sub;
        int got = 0;
        if (pkt->stream_index == idx && avcodec_decode_subtitle2(c, &sub, &got, pkt) >= 0 && got) {
            long long start = (sub.pts != AV_NOPTS_VALUE ? sub.pts / 1000 : 0) + sub.start_display_time + offset_us / 1000;
            long long dur = (long long)sub.end_display_time - sub.start_display_time;
            if (dur <= 0 && pkt->duration > 0)
                dur = av_rescale_q(pkt->duration, st->time_base, (AVRational){1, 1000});
            if (dur <= 0)
                dur = 5000;
            /* Moved before the start: what is left of it shows from 0. */
            if (start < 0) {
                dur += start;
                start = 0;
            }
            for (unsigned i = 0; i < sub.num_rects; i++) {
                if (!sub.rects[i]->ass || dur <= 0)
                    continue;
                struct ext_event *ev = realloc(x.ev, sizeof *ev * (x.nev + 1));
                if (!ev)
                    break;
                x.ev = ev;
                x.ev[x.nev++] = (struct ext_event){strdup(sub.rects[i]->ass), start, dur};
            }
            avsubtitle_free(&sub);
        }
        av_packet_unref(pkt);
    }
    struct ext_sub *all = realloc(t->ext, sizeof *all * (t->next + 1));
    if (!all) {
        r = AVERROR(ENOMEM);
        goto done;
    }
    t->ext = all;
    t->ext[t->next] = x;
    memset(&x, 0, sizeof x);
    r = TAV_EXTERNAL + t->next++;
done:
    if (r < 0)
        err_str(r, err, errlen);
    ext_free(&x);
    avcodec_free_context(&c);
    avformat_close_input(&f);
    io_free(&pb);
    av_packet_free(&pkt);
    return r;
}

int tav_no_timestamps(tav *t) {
    return t->synth;
}

int tav_remove_subtitle(tav *t, int id) {
    int k = id - TAV_EXTERNAL;
    if (id < TAV_EXTERNAL || k >= t->next || t->ext[k].removed)
        return AVERROR(EINVAL);
    if (t->si == id)
        sub_off(t);
    ext_free(&t->ext[k]);
    t->ext[k].removed = 1;
    return 0;
}

/* ------------------------------------------------------------- ALSA ---- */

struct tav_pcm {
    snd_pcm_t *pcm;
    int rate, channels, bytes;
    /* Passthrough: the card and IEC958 control set to non-audio, and the
     * status it had, put back on close. */
    int iec_card, iec_index;
    unsigned char iec_old[4];
};

/* Set an HDMI/S/PDIF output's channel status ("IEC958 Playback Default"
 * `index` of card `card`); the previous one into `old`. */
static int set_iec958(int card, int index, const unsigned char aes[4], unsigned char old[4]) {
    char name[16];
    snprintf(name, sizeof name, "hw:%d", card);
    snd_ctl_t *ctl;
    int r = snd_ctl_open(&ctl, name, 0);
    if (r < 0)
        return r;
    snd_ctl_elem_id_t *id;
    snd_ctl_elem_id_alloca(&id);
    snd_ctl_elem_id_set_interface(id, SND_CTL_ELEM_IFACE_MIXER);
    snd_ctl_elem_id_set_name(id, SND_CTL_NAME_IEC958("", PLAYBACK, DEFAULT));
    snd_ctl_elem_id_set_index(id, (unsigned)index);
    snd_ctl_elem_value_t *v;
    snd_ctl_elem_value_alloca(&v);
    snd_ctl_elem_value_set_id(v, id);
    r = snd_ctl_elem_read(ctl, v);
    if (r >= 0) {
        snd_aes_iec958_t iec;
        snd_ctl_elem_value_get_iec958(v, &iec);
        if (old)
            memcpy(old, iec.status, 4);
        memcpy(iec.status, aes, 4);
        snd_ctl_elem_value_set_iec958(v, &iec);
        r = snd_ctl_elem_write(ctl, v);
    }
    snd_ctl_close(ctl);
    return r;
}

tav_pcm *tav_pcm_open_iec(int card, int device, int ctl_index, int rate, int channels, char *err, int errlen) {
    /* Non-audio (the receiver decodes), consumer, rate as sent: 768 kHz
     * for 8-channel high bit rate. */
    unsigned char fs;
    switch (channels == 8 ? 768000 : rate) {
    case 32000: fs = IEC958_AES3_CON_FS_32000; break;
    case 44100: fs = IEC958_AES3_CON_FS_44100; break;
    case 88200: fs = IEC958_AES3_CON_FS_88200; break;
    case 96000: fs = IEC958_AES3_CON_FS_96000; break;
    case 176400: fs = IEC958_AES3_CON_FS_176400; break;
    case 192000: fs = IEC958_AES3_CON_FS_192000; break;
    case 768000: fs = 0x09; break; /* IEC958_AES3_CON_FS_768000 */
    default: fs = IEC958_AES3_CON_FS_48000;
    }
    unsigned char aes[4] = {IEC958_AES0_NONAUDIO | IEC958_AES0_CON_NOT_COPYRIGHT,
                            IEC958_AES1_CON_ORIGINAL | IEC958_AES1_CON_PCM_CODER, 0, fs};
    unsigned char old[4];
    int r = set_iec958(card, ctl_index, aes, old);
    if (r < 0) {
        snprintf(err, errlen, "can't mark the output as non-audio: %s", snd_strerror(r));
        return NULL;
    }
    char dev[32];
    snprintf(dev, sizeof dev, "hw:%d,%d", card, device);
    /* Bit exact: hw, S16_LE, no conversion. */
    tav_pcm *p = tav_pcm_open(dev, rate, channels, 16, err, errlen);
    if (!p) {
        set_iec958(card, ctl_index, old, NULL);
        return NULL;
    }
    p->iec_card = card;
    p->iec_index = ctl_index;
    memcpy(p->iec_old, old, 4);
    return p;
}

tav_pcm *tav_pcm_open(const char *dev, int rate, int channels, int bits, char *err, int errlen) {
    snd_pcm_t *pcm;
    int r = snd_pcm_open(&pcm, dev, SND_PCM_STREAM_PLAYBACK, 0);
    if (r < 0) {
        snprintf(err, errlen, "%s", snd_strerror(r));
        return NULL;
    }
    /* 200 ms of buffer: enough to ride over a slow decode, short enough
     * that pause and seek answer at once. */
    r = snd_pcm_set_params(pcm, bits > 16 ? SND_PCM_FORMAT_S32_LE : SND_PCM_FORMAT_S16_LE, SND_PCM_ACCESS_RW_INTERLEAVED,
                           channels, rate, 1, 200000);
    if (r < 0) {
        snprintf(err, errlen, "%s", snd_strerror(r));
        snd_pcm_close(pcm);
        return NULL;
    }
    struct tav_pcm *p = calloc(1, sizeof *p);
    if (!p) {
        snprintf(err, errlen, "out of memory");
        snd_pcm_close(pcm);
        return NULL;
    }
    p->pcm = pcm;
    p->rate = rate;
    p->channels = channels;
    p->bytes = bits > 16 ? 4 : 2;
    p->iec_card = -1;
    return p;
}

int tav_pcm_write(tav_pcm *p, const void *samples, int frames) {
    const uint8_t *data = samples;
    while (frames > 0) {
        snd_pcm_sframes_t n = snd_pcm_writei(p->pcm, data, frames);
        if (n < 0) {
            n = snd_pcm_recover(p->pcm, (int)n, 1);
            if (n < 0)
                return (int)n;
            continue;
        }
        data += (size_t)n * p->channels * p->bytes;
        frames -= (int)n;
    }
    return 0;
}

int64_t tav_pcm_delay_us(tav_pcm *p) {
    snd_pcm_sframes_t d = 0;
    if (snd_pcm_delay(p->pcm, &d) < 0 || d < 0)
        return 0;
    return (int64_t)d * 1000000 / p->rate;
}

void tav_pcm_drop(tav_pcm *p) {
    snd_pcm_drop(p->pcm);
    snd_pcm_prepare(p->pcm);
}

void tav_pcm_drain(tav_pcm *p) {
    snd_pcm_drain(p->pcm);
}

void tav_pcm_close(tav_pcm *p) {
    if (!p)
        return;
    snd_pcm_close(p->pcm);
    if (p->iec_card >= 0)
        set_iec958(p->iec_card, p->iec_index, p->iec_old, NULL);
    free(p);
}

void tav_strerror(int e, char *buf, int len) {
    if (e == TAV_ENOSOFTWARE && buf && len > 0) {
        snprintf(buf, len, "software video decoding is off");
        return;
    }
    av_strerror(e, buf, len);
}
