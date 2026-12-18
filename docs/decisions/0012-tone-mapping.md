# 0012: HDR video on an SDR screen is tone-mapped, on the GPU when it can

**Decision.** HDR video (PQ / HDR10, HLG) shown while the TV isn't in HDR
(HDR Off, or a TV or GPU that can't take it, decision 0013) is
tone-mapped into SDR by the player, with a curve the user picks: Settings
> Display > Advanced > Tone mapping. HDR10 decoded on the GPU with the Natural curve
is tone-mapped by the GPU and stays there (see *On the GPU*). Where the
shell draws with the GPU (decision 0044), the rest is tone-mapped by its
shader with the same curves, whether the frame was decoded on the GPU or
not; else by the CPU, in `src/lib/av/csrc/tonemap.c`.

**The curves.** Each maps the content's brightness, up to its peak, onto
the SDR screen, whose 100% stands for diffuse white (203 nits, ITU-R
BT.2408):

- **Natural** (default): ITU-R BT.2390's EETF, in PQ space. Exact up to a
  knee, then a smooth roll-off reaching white at the content's peak.
- **Bright**: Natural on the picture brightened by half, for a bright
  room; highlights are compressed more.
- **Filmic**: John Hable's filmic curve, a toe and a shoulder: deeper
  shadows, soft highlights.
- **Reference**: exact up to diffuse white, anything brighter clipped.

The content's peak is its MaxCLL, else its mastering display's peak
(frame side data, else the container's), else 1000 nits; HLG is always
1000 nits (its reference display) with its system gamma (OOTF) applied.

**How, on the CPU.** swscale scales and converts each HDR frame to RGB48, still in
the source's transfer. Per pixel: each channel to linear light, the curve
on the brightest channel (one gain for all three, so hues hold while
highlights are compressed), BT.2020 to BT.709 primaries, then encoded for
a gamma 2.4 (BT.1886) screen. Tables (rebuilt only when the curve, the
transfer or the peak changes) do the transfers and the curve; the 8-bit
output is dithered with an 8x8 ordered (Bayer) pattern from a table with 8
more bits, so 10-bit gradients (skies) don't band. Rows are split across
every core, by a pool of threads made with the first frame and kept for
the title (no thread is started per frame). A 1080p frame takes about
18 ms on one desktop core, 4 ms across cores.

The player reads the setting at open and again whenever the shell writes
the settings file while playing; a change applies from the next frame. The information panel shows the curve,
the transfer and the peak in use.

**On the GPU.** Taking a GPU-decoded 4K frame to the CPU to tone-map it
costs more than the tone mapping (decision 0017: copying it out of GPU
memory alone is 18 ms), so where the frame could otherwise go on a display
plane, the GPU does it: VA-API video processing (`vpp_tone_map` in
`tav.c`) with the driver's HDR to SDR tone mapping filter, from the
decoder's surface into an NV12 BT.709 (limited range) surface of a pool of
its own, which goes on the plane in place of the decoder's. Nothing is
copied and the CPU does nothing per frame. The driver is told the content's
peak (as above) as the HDR10 metadata's MaxCLL and mastering peak, and the
mastering display's primaries.

Only some of it can be done there:

- *The driver's curve.* VA-API offers a tone mapping filter, not a curve:
  the driver picks it (Intel's iHD: a roll-off to the peak it is told,
  close to Natural). So Natural goes to the GPU, and Bright, Filmic and
  Reference stay on the CPU, exact but costly; the information panel says
  so ("Filmic tone mapping is done by the CPU").
- *HDR10 only.* VA-API's tone mapping takes HDR10 metadata; HLG stays on
  the CPU.
- *Drivers that have it.* The filter (with HDR to SDR in its caps) is
  looked for once per title; Mesa's drivers (AMD) have none. If it is
  missing, or the driver fails a frame, the title is tone-mapped by the CPU
  from then on and the panel says why.

The panel shows "Natural · PQ peak N nits, on the GPU". The driver's curve
hasn't been compared against the CPU's yet.

**Not done.** Dolby Vision's dynamic metadata is ignored (its HDR10 base
layer is what plays).

**Since.** [Decision 0044](0044-rendering.md): where the shell composes
video with OpenGL ES, the other curves, HLG, and drivers without the
filter are tone-mapped by its shader. Frames made by the CPU (decoded in
software, or copied out of a decoder whose surfaces the shader can't
import: the Pis') go to it too, in Y'CbCr: the CPU only scales them. The
CPU tone-maps only where the shell draws without the GPU.
