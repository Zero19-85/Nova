#include <windows.h>
#include <d3d11.h>
#include <d3d11_1.h>
#include <d3d11_3.h>
#include <d3dcompiler.h>
#include <stdio.h>
#include <stdarg.h>
#include <io.h>       // _open_osfhandle, _dup2, _close
#include <fcntl.h>    // _O_APPEND, _O_TEXT
#include <vector>
#include <atomic>
#include <mutex>

#include "nvEncodeAPI.h"
#include "NvEncoderD3D11.h"
#include "snapshot.h"
#include "recorder.h"

// ==================== SHIM FILE LOGGER ====================
// Writes to the same nova.log as the Rust side.
// Called by InitShimLog() which is the first shim function invoked from Rust.

static HANDLE g_logFile = INVALID_HANDLE_VALUE;

// ShimLog: write a formatted message to the log file AND to CRT stdout.
// Use this instead of ShimLog() everywhere in this file.
static void ShimLog(const char* fmt, ...) {
    char buf[4096];
    va_list args;
    va_start(args, fmt);
    int n = vsnprintf(buf, (int)sizeof(buf) - 2, fmt, args);
    va_end(args);
    if (n <= 0) return;
    if (n >= (int)sizeof(buf) - 1) n = (int)sizeof(buf) - 2;
    // Ensure the buffer ends with a newline so log lines don't merge.
    if (buf[n - 1] != '\n') { buf[n++] = '\n'; buf[n] = '\0'; }

    // Win32 WriteFile — works regardless of CRT stdio state, never buffered.
    if (g_logFile != INVALID_HANDLE_VALUE) {
        DWORD written = 0;
        WriteFile(g_logFile, buf, (DWORD)n, &written, nullptr);
    }
    // Also write to CRT stdout (visible in `cargo run`, no-op in service).
    fwrite(buf, 1, (size_t)n, stdout);
    fflush(stdout);
}

// Non-static bridge to ShimLog for the shim's other translation units
// (snapshot.cpp, recorder.cpp).
//
// They must log into the SAME handle rather than opening their own: two writers
// on one log file is precisely the collision that once cost this project every
// shim log line (InitShimLog opening nova.log FILE_SHARE_READ against Rust's
// write handle). One owner, one handle, everybody else calls through.
void NovaShimLogExternal(const char* fmt, ...) {
    char buf[4096];
    va_list args;
    va_start(args, fmt);
    const int n = vsnprintf(buf, (int)sizeof(buf) - 1, fmt, args);
    va_end(args);
    if (n <= 0) return;
    // "%s" and not `buf`: the text has already been formatted, and any percent
    // sign surviving in it (a path, a percentage in a message) would be read as
    // a conversion against arguments that do not exist.
    ShimLog("%s", buf);
}

// Called from Rust (encoder.rs::init_shim_log) before any other shim function.
// Opens nova.log and redirects the CRT's fd 1 / fd 2 so that any legacy
// ShimLog() calls we haven't yet converted also land in the log file.
extern "C" __declspec(dllexport) void InitShimLog(const wchar_t* log_path) {
    if (!log_path) return;

    // FILE_SHARE_READ | FILE_SHARE_WRITE is load-bearing: the Rust side already
    // holds this file open for WRITE (logger init runs first, and since Phase
    // 15.2c it shares read+write). Opening with FILE_SHARE_READ alone declares
    // "nobody else may write", which conflicts with that existing handle — the
    // open failed with a sharing violation on EVERY start, silently discarding
    // every shim log line for the whole Master/Worker era. That gap is why the
    // 2026-08-11 colour/scaling regression had to be diagnosed blind.
    g_logFile = CreateFileW(
        log_path,
        FILE_APPEND_DATA,
        FILE_SHARE_READ | FILE_SHARE_WRITE,
        nullptr,
        OPEN_ALWAYS,
        FILE_ATTRIBUTE_NORMAL,
        nullptr
    );

    if (g_logFile == INVALID_HANDLE_VALUE) {
        // Can't open the file — fall back to stdout only (useful in cargo run).
        return;
    }

    // Redirect the Win32 stdout/stderr handles so Rust's println! (which
    // already called SetStdHandle) and our own WriteFile share the same file.
    SetStdHandle(STD_OUTPUT_HANDLE, g_logFile);
    SetStdHandle(STD_ERROR_HANDLE,  g_logFile);

    // Also redirect CRT file descriptors 1 (stdout) and 2 (stderr) so plain
    // printf/std::cout output (e.g. from the NVENC SDK wrapper) lands in the
    // log too.
    //
    // Must hand _open_osfhandle a DUPLICATE, never g_logFile itself: the CRT
    // takes ownership of whatever handle it is given, and the _close(fd) below
    // would then close the very handle ShimLog's WriteFile depends on, leaving
    // every subsequent shim log line writing to a dead handle.
    HANDLE crtHandle = INVALID_HANDLE_VALUE;
    if (DuplicateHandle(GetCurrentProcess(), g_logFile,
                        GetCurrentProcess(), &crtHandle,
                        0, TRUE, DUPLICATE_SAME_ACCESS)) {
        int fd = _open_osfhandle((intptr_t)crtHandle, _O_APPEND | _O_TEXT);
        if (fd >= 0) {
            _dup2(fd, 1);
            _dup2(fd, 2);
            _close(fd);          // closes crtHandle (the CRT's copy), not g_logFile
            setvbuf(stdout, nullptr, _IONBF, 0);
            setvbuf(stderr, nullptr, _IONBF, 0);
        } else {
            CloseHandle(crtHandle);
        }
    }

    ShimLog("[Shim] InitShimLog: logging active → %S", log_path);
    ShimLog("[Shim] nova_shim.dll loaded in PID %lu  Session %lu",
        GetCurrentProcessId(), WTSGetActiveConsoleSessionId());
}

// Called from Rust (encoder.rs::init_shim_log) INSTEAD of InitShimLog when the
// Rust logger is running its non-blocking sink: `sink` is the write end of the
// in-process pipe that debug.rs drains on its own threads. ShimLog runs on the
// encode thread, and a direct WriteFile to nova.log blocks for as long as
// Windows throttles cached writes — measured at ~20 s at a time during a
// 1.2 Gbps game download (2026-10-14). A pipe write returns at once.
//
// No SetStdHandle here: Rust already pointed stdout/stderr at the same pipe,
// and nothing here needs reopening when the log rotates.
extern "C" __declspec(dllexport) void InitShimLogHandle(HANDLE sink) {
    if (!sink || sink == INVALID_HANDLE_VALUE) return;

    // Own a duplicate so the shim's lifetime is independent of Rust's handle.
    HANDLE mine = INVALID_HANDLE_VALUE;
    if (!DuplicateHandle(GetCurrentProcess(), sink, GetCurrentProcess(), &mine,
                         0, FALSE, DUPLICATE_SAME_ACCESS)) {
        return;
    }
    g_logFile = mine;

    // CRT fd 1 / fd 2 onto the pipe as well, for the SDK wrapper's printf.
    // Same duplicate-first rule as InitShimLog; no _O_APPEND — a pipe has no
    // end to seek to.
    HANDLE crtHandle = INVALID_HANDLE_VALUE;
    if (DuplicateHandle(GetCurrentProcess(), mine,
                        GetCurrentProcess(), &crtHandle,
                        0, FALSE, DUPLICATE_SAME_ACCESS)) {
        int fd = _open_osfhandle((intptr_t)crtHandle, _O_TEXT);
        if (fd >= 0) {
            _dup2(fd, 1);
            _dup2(fd, 2);
            _close(fd);
            setvbuf(stdout, nullptr, _IONBF, 0);
            setvbuf(stderr, nullptr, _IONBF, 0);
        } else {
            CloseHandle(crtHandle);
        }
    }

    ShimLog("[Shim] InitShimLogHandle: logging via the non-blocking log pipe");
    ShimLog("[Shim] nova_shim.dll loaded in PID %lu  Session %lu",
        GetCurrentProcessId(), WTSGetActiveConsoleSessionId());
}

// ==================== VIDEO PROCESSOR GLOBALS ====================
static ID3D11VideoDevice*              g_videoDevice   = nullptr;
static ID3D11VideoContext*             g_videoContext  = nullptr;
static ID3D11VideoProcessorEnumerator* g_vpEnum        = nullptr;
static ID3D11VideoProcessor*           g_vp            = nullptr;
// g_vpOutView targets NVENC's own input texture directly (see
// InitColorConversion) — there is no separate intermediate NV12 texture.
static ID3D11VideoProcessorOutputView* g_vpOutView     = nullptr;

// ==================== ENCODER GLOBALS ====================
static ID3D11Device*        g_device    = nullptr;
static ID3D11DeviceContext* g_context   = nullptr;
static NvEncoderD3D11*      g_nvEncoder = nullptr;
static std::atomic<bool>    g_force_idr{false};
// Nova RFI (reference-frame invalidation) state.
//   g_rfiSupported          — set by InitEncoder from NV_ENC_CAPS_SUPPORT_REF_PIC_INVALIDATION.
//   g_refFramesInDpb        — DPB depth (must match the maxNumRefFrames* config below);
//                             an invalidation range at least this large can't be honoured
//                             (no good older reference survives) → caller forces an IDR.
//   g_lastEncodedFrameIndex — most recent wire index handed to NVENC; an invalidation
//                             expands its range up to this (Sunshine nvenc_base parity).
static bool                 g_rfiSupported = false;
static uint32_t             g_refFramesInDpb = 5;
// Whether this host is permitted to ask for a DPB deep enough to require
// HEVC level 6.0 at 1440p. OFF by default, and that default is the product
// decision, not a placeholder -- see SetDeepDpbAuthorized.
static bool                 g_deepDpbAuthorized = false;

// How many reference frames the DPB may hold at a given picture size.
//
// This is a DECODER limit, not an encoder preference: both H.264 and HEVC cap
// the DPB by level AND picture size, and a stream that asks for more than the
// client's level allows is rejected outright rather than degraded. So the
// number is derived, never tuned.
//
//   HEVC A.4.2: MaxDpbSize collapses to maxDpbPicBuf (6) once
//   PicSizeInSamplesY exceeds 3/4 of the level's MaxLumaPs. At 3840x2160
//   (8,294,400 samples) against level 5.1's MaxLumaPs of 8,912,896 that
//   threshold is 6,684,672 -- so 4K is hard-capped at 6, and we stay one
//   under it. At 2560x1440 (3,686,400) the picture fits inside MaxLumaPs/2
//   (4,456,448), which yields min(2 * 6, 16) = 12.
//
//   H.264 A.3.1 lands in the same place by a different route: MaxDpbMbs /
//   FrameSizeInMbs is 184320/32400 = 5 at 4K and 184320/14400 = 12 at 1440p.
//
//   AV1 has exactly 8 reference slots, so it clamps there regardless.
//
// Why this matters (measured live 2026-08-22, 4K120): an invalidation can only
// be honoured while the lost frames are still in the DPB. The client reports
// loss ~10 frames after it happens, so a DPB of 5 refused 297 of 300 requests
// and every one became an IDR. Twelve covers that pipeline comfortably; five
// cannot, at any latency we can reach. Hence: RFI does real work at <=1440p
// and falls back honestly at 4K, instead of being uniformly useless.
static uint32_t dpb_depth_for_geometry(int width, int height, const GUID& codecGuid,
                                       bool deepAuthorized) {
    const uint64_t pixels = (uint64_t)(width > 0 ? width : 0)
                          * (uint64_t)(height > 0 ? height : 0);
    // 2560x1440. Anything at or below this has the level headroom for a deep
    // DPB; anything above it (4K and up) does not.
    const uint64_t kDeepDpbPixelLimit = 3686400ull;
    uint32_t depth = (pixels != 0 && pixels <= kDeepDpbPixelLimit) ? 12u : 5u;
    // 16 needs level 6.0 at 1440p (the picture then fits inside MaxLumaPs/4,
    // giving min(4 * 6, 16)). Level 5.1 decoders -- Apple TV, Raspberry Pi,
    // budget Android -- cannot hold it, and a DPB the decoder cannot honour
    // is not a degraded stream, it is a refused one. So the deep tier is
    // opt-in and 12 stays the universal default.
    if (deepAuthorized && depth == 12u) {
        depth = 16u;
    }
    if (codecGuid == NV_ENC_CODEC_AV1_GUID && depth > 8u) {
        depth = 8u; // AV1 has 8 reference slots, full stop
    }
    return depth;
}
static std::atomic<uint64_t> g_lastEncodedFrameIndex{0};
//   g_rfiConfirm         — set true when an invalidation succeeds; the NEXT
//                          encoded frame is the recovery frame.
//   g_lastFrameRecovery  — whether the most recently encoded frame WAS that
//                          recovery frame; Rust reads it to mark the wire
//                          frame type 5 (post-RFI), which the client needs to
//                          decode a P-frame whose reference was re-pointed.
static std::atomic<bool>    g_rfiConfirm{false};
static std::atomic<bool>    g_lastFrameRecovery{false};

// ── The repair queue: every repair decision is made ON THE ENCODE THREAD ──────
//
// Invalidation used to run on whichever thread delivered the client's request
// (the Worker's IPC reader, or control.rs in the monolithic host) while the
// capture thread was encoding. It widened the range to g_lastEncodedFrameIndex
// as read AT CALL TIME -- so a frame that was mid-encode in NVENC, not yet
// stamped into that variable, escaped the invalidation and became a reference
// for the "recovery" frame after it. Sunshine queues invalidations onto its
// encode thread for exactly this reason (nvenc_base / video.cpp).
//
// Now QueueRepair only records the range. EncodeFrame drains it before it
// builds the picture parameters, when the newest encoded frame is known
// exactly, and walks the whole ladder there: RFI, then LTR, then an IDR.
//
// Doing it here also lets the queue throw away a request that is already
// answered. A range that ends before the most recent IDR describes damage that
// IDR repaired -- the client simply had not seen the IDR when it asked. Live
// 2026-10-07, every Xbox session start: the client reported frames 2, 3, 4 one
// at a time, the first report bought an IDR at frame 10, and the next two
// bought IDRs at frames 13 and 16 for losses frame 10 had already healed.
static std::mutex           g_repairMutex;
static bool                 g_repairPending = false;
static uint64_t             g_repairFirst   = 0;
static uint64_t             g_repairLast    = 0;
// Whether the pending range may be charged as congestion if it falls back to
// an IDR. False only when every request merged into it was a client-side
// queue overflow (an Echo `cause: "overflow"`): that gap says the CLIENT fell
// behind, not the link. Charging it walked a 4K120 Xbox session from 39.5 to
// ~5 Mbps on 2026-10-29 over a healthy LAN.
static bool                 g_repairCharged = false;
// Wire index of the most recent IDR this encoder emitted.
static std::atomic<uint64_t> g_lastIdrFrameIndex{0};
// Repairs that fell all the way through to an IDR since Rust last asked. That
// outcome -- the gap outran every cheap repair -- is the honest congestion
// signal, and only the encode thread knows it now.
static std::atomic<uint32_t> g_repairIdrFallbacks{0};

// ── Long-term reference (LTR) frames ─────────────────────────────────────────
//
// Tier 1 of the stream-integrity plan: recover from packet loss WITHOUT
// spending a keyframe.
//
// Nova's only mid-session repair today is a full IDR, and at 4K120 that is the
// single most expensive and worst-looking frame in the stream. LTR gives the
// encoder a second option: mark a frame as a long-term reference, keep it in
// the DPB, and when the client loses sync encode the next P-frame against that
// known-good picture instead. The repair then costs an ordinary P-frame.
//
// **"LTR Per Picture" mode** (`ltrTrustMode = 0`), which the SDK header
// explicitly prefers -- Trust mode is documented as discouraged and may be
// deprecated. The host marks explicitly (`ltrMarkFrame` + `ltrMarkFrameIdx`)
// and references explicitly (`ltrUseFrames` + `ltrUseFrameBitmap`).
//
// **DPB budget, and why this cannot break level compliance.** LTR frames live
// INSIDE the existing DPB -- `maxNumRefFrames`/`maxNumRefFramesInDPB` is still
// `g_refFramesInDpb` and is not raised by a single slot. At 4K that is 5 total:
// kLtrNumFrames of them long-term, the rest short-term. Nothing here changes
// `max_dec_frame_buffering`, so the level a stream conforms to is exactly what
// it was before. Two slots is deliberately conservative for the 4K case, where
// the whole DPB is only 5 deep.
//
// **Whose picture is it anyway.** A long-term reference is only useful if the
// CLIENT still holds that frame. The host cannot know that on its own, which is
// what `NotifyLtrAcked` is for -- Echo reports the newest frame index it
// decoded, and recovery then references a frame the client has provably seen.
// Without an ack (Moonlight) the host falls back to the OLDEST live slot, which
// is the one most likely to have arrived, and the caller is responsible for
// escalating to an IDR if that guess turns out to be wrong. Guessing wrong
// costs one cheap P-frame; the escalation policy lives in Rust beside the
// repair-request handling.
static const uint32_t kLtrNumFrames = 2;

// How often a frame is marked as a long-term reference, as a fraction of the
// frame rate -- so ~0.5 s at any cadence. Two slots then hold roughly 0.5-1.0 s
// of history. Marking faster narrows what a fallback can repair (the newest LTR
// may be inside the same loss burst); marking slower makes the recovery P-frame
// expensive, because it carries everything that changed since.
static const uint32_t kLtrMarkDivisor = 2;

static bool                  g_ltrSupported = false;
static bool                  g_ltrActive    = false;
static uint32_t              g_ltrMarkInterval  = 60;
static uint32_t              g_ltrMarkCountdown = 0;
static uint32_t              g_ltrNextMarkIdx   = 0;
// Wire frame index currently held in each LTR slot; 0 = slot empty. Written and
// read only on the encode thread, so no atomic is needed.
static uint64_t              g_ltrSlotFrame[kLtrNumFrames] = { 0 };
// Newest wire frame index the client has confirmed decoding (Echo only).
// 0 = no acknowledgement channel, fall back to oldest-slot.
static std::atomic<uint64_t> g_ltrAckedFrame{0};
// LTR bitmap the NEXT encoded frame must reference; 0 = none pending.
static std::atomic<uint32_t> g_ltrUsePending{0};
// Whether the frame just encoded was an LTR recovery frame, so Rust can mark it
// on the wire for a client that needs telling.
static std::atomic<bool>     g_lastFrameLtrRecovery{false};

// ── Intra refresh ─────────────────────────────────────────────────────────────
//
// ON, but at the reference cadence — NOT the old `period = cnt = fps`.
//
// Nova originally enabled it unconditionally at `period = cnt = fps`: a refresh
// wave sweeping the entire frame once per SECOND, forever, every frame carrying
// intra macroblocks. That is 2.5x the per-frame intra of the reference setting
// with no rest period and no single-slice, and a rolling intra band is a
// visible quality discontinuity that under CBR also steals bits from the
// content on every frame. Live symptom (2026-08-11): "still kinda flashy,
// especially going over things clickable" — worst on crisp UI edges.
//
// Sunshine (`nvenc_base.cpp:343`) and Apollo (`:329`) gate the whole block on
// the client asking (`x-ss-video[0].intraRefresh`) and otherwise leave it off.
// Turning it off here to match cost us the picture: with an INFINITE GOP there
// are no periodic keyframes, this HEVC client requested exactly 2 IDRs in a
// whole session, and RFI is inert for it (0 recoveries) — so nothing repaired
// transient corruption and wrong/missing regions persisted indefinitely. The
// references can default it off because they rely on clients that request IDRs
// on loss; ours does not, so the rolling refresh IS Nova's repair mechanism.
//
// Keep it, at the references' values: a slow sweep (299 frames) once every 300
// — ~2.5 s at 120 fps instead of every second — and single-sliced, which Nova
// never set. Same repair property, a fraction of the visible cost.
// OFF since 2026-08-23. The rolling sweep was Nova's repair path of last
// resort, and it is no longer needed: reference-frame invalidation now
// services ~68% of repairs with a P-frame (135/198 live at 1440p120 with a
// 16-frame DPB), the rest fall back to on-demand IDRs, and the client asks
// aggressively -- 198 repair requests in a single session, against the ~2 per
// session that originally made a passive repair path necessary.
//
// What it cost while it ran: a band of intra macroblocks crossing every frame
// forever, visible on crisp UI edges as a sweeping line, and under CBR those
// intra blocks are paid for by the content around them on every single frame.
//
// Re-enabling this is the correct move if RFI is ever turned off, if a client
// stops requesting repairs, or if the DPB drops back to 5 (4K) AND the IDR
// fallback proves insufficient. It is a safety net, not a quality feature --
// do not switch it back on to "improve" a picture.
//
// 2026-09-21: the third condition came true, measured. On a 4K120 HEVC Echo
// session (DPB 5, the shallow tier) the operator reported a small stuck
// artefact that never healed and appeared to travel with a window being
// dragged -- which is what decoder damage looks like once motion compensation
// starts predicting the moving content FROM the damaged region. The session's
// repair traffic explains why nothing scrubbed it: 4 keyframe requests and 7
// invalidations in a whole session, against the ~198 per session that make RFI
// a sufficient repair path at 1440p. A 5-frame DPB only spans 5 frames of
// invalidation, so most damage at 4K cannot be repaired by re-pointing a
// reference at all, and with an infinite GOP nothing else ever touches those
// macroblocks.
//
// So the switch is no longer global: it follows the DPB depth, which is the
// thing the condition was actually about. Shallow DPB (4K and up, or AV1's 8
// slots) gets the rolling sweep back as its safety net; the deep tier (<=1440p,
// 12 or 16 slots) keeps it off, because there RFI demonstrably services ~68% of
// repairs with a P-frame and the sweep would only cost picture. Set once in
// InitEncoder beside g_refFramesInDpb -- the two must never disagree.
static const uint32_t kIntraRefreshPeriod  = 300;
static const uint32_t kIntraRefreshCnt     = 299;

// DPB depth at or below which the rolling sweep is the repair path of last
// resort. 5 is the 4K tier; 8 is AV1's ceiling. 12 and 16 are the deep tier.
static const uint32_t kShallowDpbForIntraRefresh = 8;

// Whether THIS session enabled the sweep. Derived from g_refFramesInDpb in
// InitEncoder; read by the three codec config blocks and the [IR] log line.
static bool g_intraRefreshActive = false;

// ── Encoder quality tuning ([stream] nvenc_preset / nvenc_aq in nova.toml) ──
//
// P1 with AQ off is Sunshine's recipe and was Nova's only configuration until
// 2026-12-10. Set by Rust before each InitEncoder; read once per session there.
// Higher presets spend more NVENC time per frame searching for a better
// encoding of the same bits, so every step must be measured against the
// frame budget (8.3 ms at 120 fps) — see the encode_bench test in Rust.
static std::atomic<int> g_nvencPreset{1};      // 1..7 = P1..P7
static std::atomic<int> g_nvencAqMode{0};      // bit 0 spatial, bit 1 temporal
static std::atomic<int> g_nvencAqStrength{0};  // spatial strength 1..15, 0 = driver auto
static const int kAqSpatial  = 1;
static const int kAqTemporal = 2;

extern "C" __declspec(dllexport) void SetEncoderTuning(int preset, int aq_mode, int aq_strength) {
    g_nvencPreset.store(preset < 1 ? 1 : preset > 7 ? 7 : preset);
    g_nvencAqMode.store(aq_mode & (kAqSpatial | kAqTemporal));
    g_nvencAqStrength.store(aq_strength < 0 ? 0 : aq_strength > 15 ? 15 : aq_strength);
}

static const GUID& PresetGuid(int preset) {
    switch (preset) {
        case 2:  return NV_ENC_PRESET_P2_GUID;
        case 3:  return NV_ENC_PRESET_P3_GUID;
        case 4:  return NV_ENC_PRESET_P4_GUID;
        case 5:  return NV_ENC_PRESET_P5_GUID;
        case 6:  return NV_ENC_PRESET_P6_GUID;
        case 7:  return NV_ENC_PRESET_P7_GUID;
        default: return NV_ENC_PRESET_P1_GUID;
    }
}

// ── Encoder benchmark support (never enabled on the streaming path) ─────────
//
// With g_benchRecon set before InitEncoder, the session is created with
// reconstructed-frame output and every frame's reconstruction — exactly the
// picture a decoder displays — lands in g_reconTex. BenchReadPlanes copies it
// and the encoder's own input (g_nvencInputTex) back to the CPU so the Rust
// benchmark can score the encode without a decoder.
static bool              g_benchRecon      = false;
static bool              g_reconActive     = false;
static ID3D11Texture2D*  g_reconTex        = nullptr;
static ID3D11Texture2D*  g_benchStageSrc   = nullptr;
static ID3D11Texture2D*  g_benchStageRecon = nullptr;
static std::atomic<uint32_t> g_lastFrameAvgQp{0};

extern "C" __declspec(dllexport) void SetBenchReconOutput(int on) { g_benchRecon = on != 0; }

// Average QP NVENC reports for the last encoded frame.
extern "C" __declspec(dllexport) uint32_t LastFrameAvgQp() { return g_lastFrameAvgQp.load(); }

// 2026-10-12: the sweep is an Echo-only safety net. The 2026-09-21 artefact
// was an Echo session, whose client could hold damage it never reported.
// Moonlight cannot: moonlight-common-c requests an IDR for every frame it
// fails to reassemble or decode, and the Master re-sends an unconfirmed
// repair keyframe (control.rs IDR_REPAIR_RETRY_DELAYS) -- the configuration
// that ran 4K Moonlight before the sweep came back. What the sweep DID do to
// a 4K120 Moonlight/Xbox session was paint a visible line travelling down the
// picture every ~2.5 s. Default false (GameStream-safe, and all the monolithic
// run() ever serves); the Worker sets it per session from ConfigureStart.
static bool g_intraRefreshAllowed = false;

// How many frames' worth of bits the CBR rate controller may hold in its VBV.
//
// This was 1 -- the tightest possible setting, chosen for latency: a frame can
// never draw on more than its own budget, so it can never take longer than one
// frame-time to transmit. The cost was invisible until it was measured. At
// 4K120 on a 47.5 Mbps session, one frame's budget is 49,466 bytes, and an IDR
// gets exactly that -- 0.048 bits per pixel for a 3840x2160 intra frame, where
// a clean 4K keyframe wants roughly ten times more. Every repair keyframe was
// therefore emitted visibly blocky, and the P-frames after it spent the next
// second refining it back. On a still picture that pulse is the only thing
// moving on screen, which is exactly the "flashing" reported live 2026-08-31.
//
// 4 frames lets a keyframe overshoot and repay it over the frames that follow.
// The worst case is bounded and small: at 120 fps this is 33 ms of VBV, and
// only a keyframe ever draws the full allowance -- steady-state P-frames are
// nowhere near it, so ordinary latency is unchanged.
//
// This is a stopgap and should be re-read once LTR recovery lands. The real
// answer is to stop sending keyframes to repair loss at all, at which point the
// keyframe budget stops being on the hot path for anything a user can see.
static const uint32_t kVbvFrames = 4;


// Should CBR pad frames it did not need, so every frame costs the full budget?
//
// This was on, added in Phase 10 to stop QP oscillation on static frames -- CBR
// under-spending on an easy frame and then over-correcting, which shows up as
// "pulsing" text. That reasoning was sound at the time, but it was paired with a
// single-frame VBV (kVbvFrames was 1), which is the configuration that makes the
// oscillation worst: with no buffer to smooth across, the controller has to
// correct within every single frame.
//
// The cost, measured live 2026-08-31 at 4K120: a desktop whose content genuinely
// changed only a couple of times a second still cost **54 Mbps on the wire**,
// because every frame -- real or duplicate -- was padded back up to 49,466 bytes.
// Median gap between real captured frames was 56 slots; the p90 was 2,934. Nearly
// all of that bandwidth was zero-information padding, and it loaded the link
// continuously, which is what produced the packet loss behind the repair-keyframe
// flashing.
//
// Turning it off is only safe because kVbvFrames is now 4: the VBV itself absorbs
// the frame-to-frame variation filler was inserted to hide, which is how ordinary
// adaptive streaming is configured. A static screen now costs what a static screen
// should cost, and the saved headroom goes to the frames that actually need it.
//
// If "pulsing" text ever comes back on a still image, this is the one-line flip --
// but raise kVbvFrames first, because a bigger VBV addresses the same problem
// without paying for it in bandwidth.
static const bool kEnableFillerData = false;

// Master switch for long-term-reference recovery (Tier 1). Off makes the shim
// behave exactly as it did before: no marking, no LTR references, and
// ArmLtrRecovery() always answers "no reference available" so every caller
// falls back to the IDR path it used before.
static const bool kEnableLtr = true;

// The per-session half of that switch. The Worker clears it for Echo sessions
// unless `[echo] long_term_refs` asks otherwise: 2026-10-28, an Xbox Echo
// session decoded with no loss and no decode error yet showed minutes-old
// pictures in wrong colours, and each LTR re-mark carried the damage forward
// until a keyframe cleared it. Off also restores numRefL0 = 1, so the session
// runs exactly the reference structure it had before LTR landed (7b8d25a).
// Default true: GameStream sessions, and all the monolithic run() serves.
static bool g_ltrAllowed = true;
// Persisted encoder configuration so ReconfigureBitrate() can rebuild
// NV_ENC_RECONFIGURE_PARAMS from the exact params the encoder was created
// with (only rate-control fields changed).
static NV_ENC_INITIALIZE_PARAMS g_initParams = {};
static NV_ENC_CONFIG            g_encConfig  = {};
static int                      g_encoderFps = 60;
// Cached per-session ENCODER (output) dimensions, set once in
// InitColorConversion. Eliminates the per-frame COM GetDesc() round-trip in the
// EncodeFrame hot path.
static UINT        g_encWidth   = 0;
static UINT        g_encHeight  = 0;
static DXGI_FORMAT g_captureFmt = DXGI_FORMAT_UNKNOWN; // initial guess; the real
                                                       // one comes from the source
                                                       // texture (see g_capFmt)

// ── Capture geometry, decoupled from the encoder's ────────────────────────────
//
// The encoder ALWAYS runs at the session's negotiated size, because a Moonlight
// client fixes its decoder's resolution and HDR profile when the session starts
// — changing either mid-session corrupts it permanently (live 2026-08-10: black
// frame with a green region, requiring an app relaunch on the client). What we
// can capture, meanwhile, changes underneath a live session: the logon screen is
// the physical monitor at its own resolution in SDR (a SYSTEM-fallback Worker
// cannot drive the VDD at all — SetDisplayConfig is denied on the Winlogon
// desktop), and the signed-in desktop is the VDD at the negotiated size.
//
// So the shim scales: the composite texture matches the SOURCE, and the YUV
// conversion draw stretches it into the encoder-sized surface with an
// aspect-preserving fit. This is also what permanently kills the "green frame"
// bug class — the old code sized the composite to the ENCODER and relied on
// CopyResource, which silently no-ops on a size/format mismatch and left the
// texture uninitialised (that garbage is the green).
//
// Re-read from the source texture only when its identity changes (a capture
// rebind allocates a new texture), keeping the hot path free of GetDesc.
static ID3D11Texture2D* g_lastSrcTex = nullptr;
static UINT             g_capWidth   = 0;
static UINT             g_capHeight  = 0;
static DXGI_FORMAT      g_capFmt     = DXGI_FORMAT_UNKNOWN;

// Destination rect for the scaled image inside the encoder surface. Even-aligned
// so the half-resolution UV pass lands on exact chroma sample boundaries.
static UINT g_dstX = 0, g_dstY = 0, g_dstW = 0, g_dstH = 0;
// True when the fit leaves bars (source and session aspect ratios differ), i.e.
// the planes must be cleared to black before the draw.
static bool g_letterboxed = false;

// Recompute the aspect-preserving fit of g_capWidth x g_capHeight into
// g_encWidth x g_encHeight. Equal aspect ratios (the common 16:9 → 16:9 case)
// produce a full-surface rect and no clears.
static void UpdateScaleRect() {
    if (!g_capWidth || !g_capHeight || !g_encWidth || !g_encHeight) {
        g_dstX = g_dstY = 0;
        g_dstW = g_encWidth;
        g_dstH = g_encHeight;
        g_letterboxed = false;
        return;
    }
    // Scale by the tighter of the two axes, in integer math to avoid a
    // rounding disagreement between width and height.
    const uint64_t byW = (uint64_t)g_encWidth  * g_capHeight;
    const uint64_t byH = (uint64_t)g_encHeight * g_capWidth;
    UINT w, h;
    if (byW <= byH) {           // width-limited → pillarbox-free, bars top/bottom
        w = g_encWidth;
        h = (UINT)(byW / g_capWidth);
    } else {                    // height-limited → bars left/right
        h = g_encHeight;
        w = (UINT)(byH / g_capHeight);
    }
    // Even-align size and offset: the UV pass runs at exactly half these values.
    w &= ~1u; h &= ~1u;
    if (w == 0) w = 2;
    if (h == 0) h = 2;
    g_dstW = w;
    g_dstH = h;
    g_dstX = ((g_encWidth  - w) / 2) & ~1u;
    g_dstY = ((g_encHeight - h) / 2) & ~1u;
    g_letterboxed = (w != g_encWidth) || (h != g_encHeight);
}

// ==================== HDR GLOBALS ====================
static int                    g_encoderCodec     = 0;    // 0=H264, 1=HEVC, 2=AV1
static bool                   g_isHdr            = false;
static MASTERING_DISPLAY_INFO g_masteringDisplay  = {};
static CONTENT_LIGHT_LEVEL    g_contentLightLevel = {};
static bool                   g_hdrMetadataReady  = false;
// nova.toml [hdr] luminance overrides (set by SetHdrMetadata before InitEncoder).
// BT.2020 primaries are standard constants; only the panel luminance varies.
static uint16_t g_hdrMaxLuminanceNits = 1000;  // mastering display max nit
static uint16_t g_hdrMaxCllNits       = 1000;  // MaxCLL
static uint16_t g_hdrMaxFallNits      = 400;   // MaxFALL

// Raw HEVC SEI byte payloads built by BuildHdrSeiPayloads() and injected via
// NV_ENC_PIC_PARAMS_HEVC::seiPayloadArray on every forced IDR. This replicates
// exactly what FFmpeg (and therefore Apollo/Sunshine) does internally — the
// NVENC native pMasteringDisplay/pMaxCll path is silently ignored by the driver.
static uint8_t          g_mdcvSeiBytes[24]    = {};  // SEI type 137 payload
static uint8_t          g_cllSeiBytes[4]      = {};  // SEI type 144 payload
static NV_ENC_SEI_PAYLOAD g_hdrSeiPayloads[2] = {};

// HDR compute shader bridge: converts WGC's R16G16B16A16_FLOAT (linear scRGB)
// directly to P010 YCbCr 4:2:0 via ID3D11Device3 per-plane typed UAVs on a
// single DXGI_FORMAT_P010 intermediate texture (R16_UNORM for Y, R16G16_UNORM
// for UV). A single CopyResource (P010→P010, same format) then feeds NVENC —
// bypassing both the VP (which zeros chroma on P2020 declarations) and NVENC's
// internal RGB→YCbCr converter (hardwired BT.709, ignores HDR input).
// Each 8×8 thread group covers a 16×16 pixel tile (2×2 pixels per thread),
// writing 4 luma samples and 1 averaged chroma sample per thread.
static const char* kHdrCsHlsl = R"(
Texture2D<float4>         InputTex : register(t0);
RWTexture2D<unorm float>  YPlane   : register(u0);  // P010 plane 0 via R16_UNORM UAV
RWTexture2D<unorm float2> UVPlane  : register(u1);  // P010 plane 1 via R16G16_UNORM UAV

static const float3x3 scRGB_to_BT2020 = {
    0.627404f, 0.329282f, 0.0433136f,
    0.069097f, 0.919540f, 0.0113612f,
    0.016391f, 0.088013f, 0.895595f
};

// BT.2020 Non-Constant Luminance RGB to YCbCr (full-range coefficients).
static const float3x3 BT2020_to_YUV = {
     0.262700f,  0.678000f,  0.059300f,
    -0.139630f, -0.360370f,  0.500000f,
     0.500000f, -0.459786f, -0.040214f
};

float3 LinearToPQ(float3 linearColor) {
    // Windows scRGB: 1.0 = 80 nit SDR white, 125.0 = 10000 nit HDR peak.
    float3 L  = saturate(linearColor / 125.0f);
    float  m1 = 2610.0f / 16384.0f;
    float  m2 = (2523.0f / 4096.0f) * 128.0f;
    float  c1 = 3424.0f / 4096.0f;
    float  c2 = (2413.0f / 4096.0f) * 32.0f;
    float  c3 = (2392.0f / 4096.0f) * 32.0f;
    float3 Lp = pow(L, m1);
    return pow((c1 + c2 * Lp) / (1.0f + c3 * Lp), m2);
}

[numthreads(8, 8, 1)]
void main(uint3 DTid : SV_DispatchThreadID) {
    uint2 pos = DTid.xy * 2;

    // Bounds guard for non-16-aligned heights (e.g. 1080p: 1080 % 16 != 0).
    uint w, h;
    InputTex.GetDimensions(w, h);
    if (pos.x + 1 >= w || pos.y + 1 >= h) return;

    float3 rgb00 = LinearToPQ(mul(scRGB_to_BT2020, InputTex[pos].rgb));
    float3 rgb10 = LinearToPQ(mul(scRGB_to_BT2020, InputTex[pos + uint2(1, 0)].rgb));
    float3 rgb01 = LinearToPQ(mul(scRGB_to_BT2020, InputTex[pos + uint2(0, 1)].rgb));
    float3 rgb11 = LinearToPQ(mul(scRGB_to_BT2020, InputTex[pos + uint2(1, 1)].rgb));

    // Full Range Y: BT.2020 NCL luma maps naturally to [0, 1] for in-gamut PQ values.
    YPlane[pos]               = mul(BT2020_to_YUV, rgb00).x;
    YPlane[pos + uint2(1, 0)] = mul(BT2020_to_YUV, rgb10).x;
    YPlane[pos + uint2(0, 1)] = mul(BT2020_to_YUV, rgb01).x;
    YPlane[pos + uint2(1, 1)] = mul(BT2020_to_YUV, rgb11).x;

    // Average 4 PQ-converted pixels for 4:2:0 chroma (post-PQ averaging).
    float3 avg_rgb = (rgb00 + rgb10 + rgb01 + rgb11) * 0.25f;
    float3 yuv_avg = mul(BT2020_to_YUV, avg_rgb);
    // Shift Cb/Cr from [-0.5, 0.5] to [0.0, 1.0] for full-range UNORM storage.
    UVPlane[DTid.xy] = float2(yuv_avg.y + 0.5f, yuv_avg.z + 0.5f);
}
)";

// ── YUV conversion shader (Apollo-style typed-RTV approach) ──────────────────
// Replaces both VideoProcessorBlt (SDR) and the CS+UAV path (HDR).
// A single fullscreen-triangle vertex shader drives four pixel shaders:
//   ps_sdr_y  : BGRA8 full-range → R8_UNORM  Y  (BT.709 limited-range, plane 0 of NV12)
//   ps_sdr_uv : BGRA8 full-range → R8G8_UNORM UV (BT.709 limited-range, plane 1 of NV12)
//   ps_hdr_y  : FP16 scRGB       → R16_UNORM  Y  (BT.2020 PQ full-range, plane 0 of P010)
//   ps_hdr_uv : FP16 scRGB       → R16G16_UNORM UV(BT.2020 PQ full-range, plane 1 of P010)
// The UV viewport is set to width/2 × height/2; the same UV coords [0,1] sample the
// input at half-frequency, providing 4:2:0 bilinear downsampling automatically.
// D3D11 infers the plane from the typed RTV format (R8/R8G8 → plane 0/1 of NV12;
// R16/R16G16 → plane 0/1 of P010) — no PlaneSlice extension required.
static const char* kYuvShaderSrc = R"(
struct VS_OUT { float4 pos : SV_POSITION; float2 uv : TEXCOORD; };

VS_OUT vs_main(uint vid : SV_VertexID) {
    VS_OUT o;
    if      (vid == 0) { o.pos = float4(-1,-1,0,1); o.uv = float2(0,1); }
    else if (vid == 1) { o.pos = float4(-1, 3,0,1); o.uv = float2(0,-1); }
    else               { o.pos = float4( 3,-1,0,1); o.uv = float2(2,1); }
    return o;
}

Texture2D<float4> src : register(t0);
SamplerState      smp : register(s0);

// ── SDR: BGRA8 full-range → NV12 BT.709 limited-range ────────────────────
// Coefficients from BT.601/BT.709; limited-range scaling Y∈[16,235], UV∈[16,240].
float  ps_sdr_y (VS_OUT i) : SV_TARGET {
    float3 c = src.SampleLevel(smp, i.uv, 0).rgb;
    return 16.0/255.0 + (219.0/255.0)*(0.2126*c.r + 0.7152*c.g + 0.0722*c.b);
}
float2 ps_sdr_uv(VS_OUT i) : SV_TARGET {
    float3 c = src.SampleLevel(smp, i.uv, 0).rgb;
    float Cb = 128.0/255.0 + (112.0/255.0)*(-0.1146*c.r - 0.3854*c.g + 0.5000*c.b);
    float Cr = 128.0/255.0 + (112.0/255.0)*( 0.5000*c.r - 0.4542*c.g - 0.0458*c.b);
    return float2(Cb, Cr);
}

// ── HDR: FP16 scRGB → P010 BT.2020 NCL PQ full-range ─────────────────────
static const float3x3 scRGB_to_BT2020 = {
    0.627404f, 0.329282f, 0.043314f,
    0.069097f, 0.919540f, 0.011363f,
    0.016391f, 0.088013f, 0.895596f
};
static const float3x3 BT2020_to_YUV = {
     0.262700f,  0.678000f,  0.059300f,
    -0.139630f, -0.360370f,  0.500000f,
     0.500000f, -0.459786f, -0.040214f
};
float3 PQ(float3 L) {
    L = saturate(L / 125.0f);
    float m1 = 2610.0f/16384.0f, m2 = 128.0f*2523.0f/4096.0f;
    float c1 = 3424.0f/4096.0f,  c2 = 32.0f*2413.0f/4096.0f, c3 = 32.0f*2392.0f/4096.0f;
    float3 Lp = pow(L, m1);
    return pow((c1 + c2*Lp)/(1.0f + c3*Lp), m2);
}
float  ps_hdr_y (VS_OUT i) : SV_TARGET {
    float3 yuv = mul(BT2020_to_YUV, PQ(mul(scRGB_to_BT2020, src.SampleLevel(smp,i.uv,0).rgb)));
    return yuv.x;
}
float2 ps_hdr_uv(VS_OUT i) : SV_TARGET {
    float3 yuv = mul(BT2020_to_YUV, PQ(mul(scRGB_to_BT2020, src.SampleLevel(smp,i.uv,0).rgb)));
    return float2(yuv.y + 0.5f, yuv.z + 0.5f);
}

// ── Cross-conversions: capture colour space != session colour space ──────
// These exist because the capture backend and the SESSION are independent:
// a client can negotiate HDR10 while the only thing capturable is an SDR
// BGRA8 surface (the logon screen on a SYSTEM-fallback Worker, which cannot
// drive the VDD into FP16 — SetDisplayConfig is denied on the Winlogon
// desktop). The session's format is fixed when the client builds its decoder,
// so the SHIM adapts, never the stream.

// sRGB EOTF. Written with step()/lerp() rather than a vector ?: so it
// compiles identically on every fxc version.
float3 srgb_to_linear(float3 c) {
    float3 lo = c / 12.92f;
    float3 hi = pow(max(c + 0.055f, 0.0f) / 1.055f, 2.4f);
    return lerp(lo, hi, step(0.04045f, c));
}
float3 linear_to_srgb(float3 c) {
    float3 lo = c * 12.92f;
    float3 hi = 1.055f * pow(max(c, 0.0f), 1.0f/2.4f) - 0.055f;
    return lerp(lo, hi, step(0.0031308f, c));
}

// scRGB units: 1.0 == 80 nits. Where SDR white lands inside the HDR container
// is NOT a constant — it is the display's "SDR content brightness", which
// Windows itself uses when compositing SDR content into an Advanced Color
// surface. Nova must use the SAME value, or an SDR capture converted here and
// an FP16 capture already composited by Windows disagree, and the picture
// jumps brightness whenever the capture path switches (live 2026-08-11: a UAC
// prompt swapping WGC/FP16 for DDA/BGRA8). Fed from
// VirtualDisplay::query_sdr_white_level via SetSdrWhiteLevel; the default is
// BT.2408 reference white (203 nits) for when the query is unavailable.
cbuffer ToneMapParams : register(b0) {
    float gSdrWhiteScRGB;   // SDR white in scRGB units (nits / 80)
    float3 _toneMapPad;
};

// ── SDR BGRA8 capture → HDR10 P010 (BT.2020 NCL PQ, full range) ──────────
float3 sdr_src_to_scrgb(float2 uv) {
    return srgb_to_linear(src.SampleLevel(smp, uv, 0).rgb) * gSdrWhiteScRGB;
}
float  ps_sdr2hdr_y (VS_OUT i) : SV_TARGET {
    float3 yuv = mul(BT2020_to_YUV, PQ(mul(scRGB_to_BT2020, sdr_src_to_scrgb(i.uv))));
    return yuv.x;
}
float2 ps_sdr2hdr_uv(VS_OUT i) : SV_TARGET {
    float3 yuv = mul(BT2020_to_YUV, PQ(mul(scRGB_to_BT2020, sdr_src_to_scrgb(i.uv))));
    return float2(yuv.y + 0.5f, yuv.z + 0.5f);
}

// ── HDR FP16 capture → SDR NV12 (BT.709 limited range) ───────────────────
// scRGB shares BT.709 primaries, so this is just a white-level rescale, a
// clamp, and the sRGB OETF — no gamut matrix needed.
float3 hdr_src_to_srgb(float2 uv) {
    float3 lin = src.SampleLevel(smp, uv, 0).rgb / gSdrWhiteScRGB;
    return linear_to_srgb(saturate(lin));
}
float  ps_hdr2sdr_y (VS_OUT i) : SV_TARGET {
    float3 c = hdr_src_to_srgb(i.uv);
    return 16.0/255.0 + (219.0/255.0)*(0.2126*c.r + 0.7152*c.g + 0.0722*c.b);
}
float2 ps_hdr2sdr_uv(VS_OUT i) : SV_TARGET {
    float3 c = hdr_src_to_srgb(i.uv);
    float Cb = 128.0/255.0 + (112.0/255.0)*(-0.1146*c.r - 0.3854*c.g + 0.5000*c.b);
    float Cr = 128.0/255.0 + (112.0/255.0)*( 0.5000*c.r - 0.4542*c.g - 0.0458*c.b);
    return float2(Cb, Cr);
}
)";

// YUV conversion shader objects (shared by SDR and HDR, compiled once in InitColorConversion).
static ID3D11VertexShader* g_yuvVS       = nullptr;
static ID3D11PixelShader*  g_sdrYPS      = nullptr;  // BGRA8 → R8_UNORM    Y
static ID3D11PixelShader*  g_sdrUVPS     = nullptr;  // BGRA8 → R8G8_UNORM  UV
static ID3D11PixelShader*  g_hdrYPS      = nullptr;  // FP16  → R16_UNORM   Y
static ID3D11PixelShader*  g_hdrUVPS     = nullptr;  // FP16  → R16G16_UNORM UV
static ID3D11PixelShader*  g_sdr2hdrYPS  = nullptr;  // BGRA8 → R16_UNORM   Y  (SDR capture in an HDR session)
static ID3D11PixelShader*  g_sdr2hdrUVPS = nullptr;  // BGRA8 → R16G16_UNORM UV
static ID3D11PixelShader*  g_hdr2sdrYPS  = nullptr;  // FP16  → R8_UNORM    Y  (HDR capture in an SDR session)
static ID3D11PixelShader*  g_hdr2sdrUVPS = nullptr;  // FP16  → R8G8_UNORM  UV

// ── SDR white level (b0) ──────────────────────────────────────────────────────
// Where SDR white sits inside the HDR container, in scRGB units (nits / 80).
// Set from Rust via SetSdrWhiteLevel whenever the captured display changes;
// defaults to BT.2408 reference white (203 nits) until then. `g_sdrWhiteDirty`
// makes the GPU upload happen on the render thread, not the caller's.
struct ToneMapParams { float sdrWhiteScRGB; float pad[3]; };
static ID3D11Buffer*     g_toneMapCB    = nullptr;
static std::atomic<float> g_sdrWhiteScRGB{203.0f / 80.0f};
static std::atomic<bool>  g_sdrWhiteDirty{true};

/// Rust -> shim: the captured display's SDR white level, in scRGB units.
/// Applied to the SDR<->HDR conversion shaders on the next encoded frame.
extern "C" __declspec(dllexport) void SetSdrWhiteLevel(float scrgb_units) {
    if (!(scrgb_units > 0.0f) || scrgb_units > 100.0f) return; // ignore nonsense
    float prev = g_sdrWhiteScRGB.exchange(scrgb_units);
    if (prev != scrgb_units) {
        g_sdrWhiteDirty.store(true);
        ShimLog("🔆 SDR white level: %.3f scRGB (%.0f nits)\n",
                scrgb_units, scrgb_units * 80.0f);
    }
}

// Typed RTVs on the planar output textures.
// D3D11 selects the correct plane via format: R8→plane0, R8G8→plane1 on NV12;
//                                             R16→plane0, R16G16→plane1 on P010.
static ID3D11RenderTargetView* g_nv12YRtv  = nullptr; // R8_UNORM    → NV12 Y  plane (SDR)
static ID3D11RenderTargetView* g_nv12UVRtv = nullptr; // R8G8_UNORM  → NV12 UV plane (SDR)
static ID3D11RenderTargetView* g_p010YRtv  = nullptr; // R16_UNORM   → P010 Y  plane (HDR)
static ID3D11RenderTargetView* g_p010UVRtv = nullptr; // R16G16_UNORM→ P010 UV plane (HDR)

// HDR compute shader bridge resources (lazily created on first HDR frame in EncodeFrame).
// g_hdrCS is kept for legacy cleanup; the active HDR path uses g_hdrYPS/g_hdrUVPS + RTVs.
static ID3D11ComputeShader*       g_hdrCS      = nullptr;
static ID3D11Texture2D*           g_hdrP010Tex = nullptr; // DXGI_FORMAT_P010 intermediate
static ID3D11UnorderedAccessView* g_hdrYUAV    = nullptr; // kept for cleanup only
static ID3D11UnorderedAccessView* g_hdrUVUAV   = nullptr; // kept for cleanup only

// NVENC's pre-registered input texture — borrowed from NvEncoderD3D11 (do NOT Release).
// For HDR: P010/YUV420_10BIT — RTV shader output CopyResource'd here.
// For SDR: NV12 — RTV shader draws directly into this texture.
static ID3D11Texture2D* g_nvencInputTex = nullptr;

// ==================== CURSOR COMPOSITING GLOBALS ====================
// DXGI_OUTDUPL_POINTER_SHAPE_TYPE values (avoids pulling in dxgi1_2.h).
static const uint32_t kPointerShapeMonochrome  = 1;
static const uint32_t kPointerShapeColor       = 2;
static const uint32_t kPointerShapeMaskedColor = 4;

// Tiny fullscreen-triangle shader pair: the vertex shader emits a triangle
// that covers the whole viewport, and the pixel shader just samples the
// cursor texture. The cursor is positioned/sized purely via RSSetViewports
// (Sunshine's approach) — no per-vertex transform math needed.
static const char* kCursorShaderSrc = R"(
struct VS_OUT {
    float4 pos : SV_POSITION;
    float2 tex : TEXCOORD0;
};

VS_OUT main_vs(uint vid : SV_VertexID) {
    VS_OUT o;
    float2 t;
    if (vid == 0)      { o.pos = float4(-1, -1, 0, 1); t = float2(0, 1); }
    else if (vid == 1) { o.pos = float4(-1,  3, 0, 1); t = float2(0, -1); }
    else               { o.pos = float4( 3, -1, 0, 1); t = float2(2, 1); }
    o.tex = t;
    return o;
}

Texture2D cursorTex : register(t0);
SamplerState cursorSamp : register(s0);

float4 main_ps(VS_OUT input) : SV_TARGET {
    return cursorTex.Sample(cursorSamp, input.tex);
}
)";

static ID3D11VertexShader*       g_cursorVS          = nullptr;
static ID3D11PixelShader*        g_cursorPS          = nullptr;
static ID3D11BlendState*         g_cursorBlend       = nullptr;
static ID3D11BlendState*         g_cursorBlendInvert = nullptr;
static ID3D11SamplerState*       g_cursorSampler     = nullptr;

// Current cursor shape, uploaded as two small BGRA textures whenever DXGI
// reports a shape change (PointerShapeBufferSize > 0). Sunshine splits every
// cursor into an alpha-blended image and an XOR(invert)-blended image so
// monochrome/masked cursors (text I-beam etc.) render correctly.
static ID3D11Texture2D*          g_cursorTex     = nullptr;
static ID3D11ShaderResourceView* g_cursorSRV     = nullptr;
static ID3D11Texture2D*          g_cursorXorTex  = nullptr;
static ID3D11ShaderResourceView* g_cursorXorSRV  = nullptr;
static UINT                      g_cursorTexW    = 0;
static UINT                      g_cursorTexH    = 0;

// Render-targetable copy of the captured frame (dxgiFrame) with the cursor
// overlay drawn on top — the source for the YUV conversion passes. Re-copied
// from dxgiFrame every EncodeFrame call (see EncodeFrame), so cursor pixels
// from a previous frame never persist into this one. The capture texture
// isn't guaranteed to support D3D11_BIND_RENDER_TARGET, which is why the
// cursor is drawn onto this copy rather than dxgiFrame directly.
//
// NOTE (Phase 15 micro-stutter fix): the former g_cleanBgTex intermediate and
// the g_copyFence event-query busy-spin were removed. Both existed to guard
// against IDXGIOutputDuplication::ReleaseFrame letting DWM overwrite the
// source surface while the GPU copy was still queued — but dxgiFrame is now
// always Nova's OWN stable cache texture (WgcCapturer::cache_frame / the DDA
// staging upload), never a live duplication surface, and the only writer of
// that cache is the same capture thread through the same immediate context.
// D3D11 same-context ordering makes the extra copy + CPU stall pure overhead
// — at 4K FP16 (HDR) the removed copy alone was ~66 MB of GPU traffic per
// frame, and the spin serialized CPU against the whole queued GPU workload.
static ID3D11Texture2D*          g_compositeTex  = nullptr;
static ID3D11RenderTargetView*   g_compositeRTV  = nullptr;

// Cached SRV on g_compositeTex — built once when g_compositeTex is (re)created
// and reused every frame by both the HDR and SDR YUV shader passes. Eliminates
// the per-frame CreateShaderResourceView GPU allocation that was causing stutter
// at 60–120 Hz. Invalidated whenever g_compositeTex changes (resize/format switch).
static ID3D11ShaderResourceView* g_compositeSRV    = nullptr;
static ID3D11Texture2D*          g_compositeSrvTex = nullptr;

// Updated every frame from DXGI_OUTDUPL_FRAME_INFO.PointerPosition. Only
// touched from the single capture/encode thread, so no locking needed.
static int  g_cursorX       = 0;
static int  g_cursorY       = 0;
static bool g_cursorVisible = false;

// ==================== CURSOR COMPOSITING HELPERS ====================

// Compiles the cursor VS/PS, blend state and sampler once. Called from
// InitColorConversion since that's where we first have a device.
static bool InitCursorPipeline(ID3D11Device* device) {
    ID3DBlob* vsBlob = nullptr;
    ID3DBlob* psBlob = nullptr;
    ID3DBlob* errBlob = nullptr;

    HRESULT hr = D3DCompile(kCursorShaderSrc, strlen(kCursorShaderSrc), nullptr, nullptr, nullptr,
                             "main_vs", "vs_5_0", 0, 0, &vsBlob, &errBlob);
    if (FAILED(hr)) {
        if (errBlob) {
            ShimLog("❌ Cursor VS compile error: %s\n", (char*)errBlob->GetBufferPointer());
            errBlob->Release();
        }
        return false;
    }
    hr = device->CreateVertexShader(vsBlob->GetBufferPointer(), vsBlob->GetBufferSize(), nullptr, &g_cursorVS);
    vsBlob->Release();
    if (FAILED(hr)) return false;

    hr = D3DCompile(kCursorShaderSrc, strlen(kCursorShaderSrc), nullptr, nullptr, nullptr,
                     "main_ps", "ps_5_0", 0, 0, &psBlob, &errBlob);
    if (FAILED(hr)) {
        if (errBlob) {
            ShimLog("❌ Cursor PS compile error: %s\n", (char*)errBlob->GetBufferPointer());
            errBlob->Release();
        }
        return false;
    }
    hr = device->CreatePixelShader(psBlob->GetBufferPointer(), psBlob->GetBufferSize(), nullptr, &g_cursorPS);
    psBlob->Release();
    if (FAILED(hr)) return false;

    // Standard alpha blending (Sunshine's blend_alpha): out.rgb = src.rgb*srcA + dst.rgb*(1-srcA).
    D3D11_BLEND_DESC bdesc = {};
    D3D11_RENDER_TARGET_BLEND_DESC& rt = bdesc.RenderTarget[0];
    rt.BlendEnable           = TRUE;
    rt.SrcBlend              = D3D11_BLEND_SRC_ALPHA;
    rt.DestBlend             = D3D11_BLEND_INV_SRC_ALPHA;
    rt.BlendOp               = D3D11_BLEND_OP_ADD;
    rt.SrcBlendAlpha         = D3D11_BLEND_ZERO;
    rt.DestBlendAlpha        = D3D11_BLEND_ZERO;
    rt.BlendOpAlpha          = D3D11_BLEND_OP_ADD;
    rt.RenderTargetWriteMask = D3D11_COLOR_WRITE_ENABLE_ALL;
    hr = device->CreateBlendState(&bdesc, &g_cursorBlend);
    if (FAILED(hr)) return false;

    // Invert blending (Sunshine's blend_invert): out.rgb = src.rgb*(1-dst.rgb) + dst.rgb*(1-src.rgb).
    // Where the XOR image is white this inverts the screen; where it's
    // transparent (black) the screen passes through unchanged.
    rt.SrcBlend  = D3D11_BLEND_INV_DEST_COLOR;
    rt.DestBlend = D3D11_BLEND_INV_SRC_COLOR;
    hr = device->CreateBlendState(&bdesc, &g_cursorBlendInvert);
    if (FAILED(hr)) return false;

    D3D11_SAMPLER_DESC sdesc = {};
    sdesc.Filter         = D3D11_FILTER_MIN_MAG_MIP_LINEAR;
    sdesc.AddressU       = D3D11_TEXTURE_ADDRESS_CLAMP;
    sdesc.AddressV       = D3D11_TEXTURE_ADDRESS_CLAMP;
    sdesc.AddressW       = D3D11_TEXTURE_ADDRESS_CLAMP;
    sdesc.ComparisonFunc = D3D11_COMPARISON_NEVER;
    sdesc.MaxLOD         = D3D11_FLOAT32_MAX;
    hr = device->CreateSamplerState(&sdesc, &g_cursorSampler);
    if (FAILED(hr)) return false;

    ShimLog("✅ Cursor compositing pipeline initialized\n");
    return true;
}

// Ports Sunshine's make_cursor_alpha_image (display_vram.cpp) for the
// MONOCHROME / COLOR / MASKED_COLOR pointer shape types. Pixels that need
// "inverse of screen" treatment are left transparent here and handled by
// build_cursor_xor_image + invert blending below.
static std::vector<uint8_t> build_cursor_alpha_image(
    const uint8_t* data, size_t data_len,
    uint32_t type, uint32_t width, uint32_t height, uint32_t pitch,
    uint32_t& out_width, uint32_t& out_height)
{
    constexpr uint32_t black       = 0xFF000000;
    constexpr uint32_t white       = 0xFFFFFFFF;
    constexpr uint32_t transparent = 0x00000000;

    out_width  = 0;
    out_height = 0;

    if (type == kPointerShapeColor || type == kPointerShapeMaskedColor) {
        if (pitch == 0 || width == 0 || height == 0) return {};
        if ((size_t)pitch * height > data_len) return {};

        std::vector<uint8_t> img((size_t)width * height * 4);
        for (uint32_t y = 0; y < height; ++y) {
            memcpy(img.data() + (size_t)y * width * 4, data + (size_t)y * pitch, (size_t)width * 4);
        }

        if (type == kPointerShapeMaskedColor) {
            uint32_t* pixels = (uint32_t*)img.data();
            for (size_t i = 0; i < (size_t)width * height; ++i) {
                uint8_t alpha = (uint8_t)((pixels[i] >> 24) & 0xFF);
                if (alpha == 0xFF) {
                    // Handled by build_cursor_xor_image — transparent here.
                    pixels[i] = transparent;
                } else if (alpha == 0x00) {
                    // Fully opaque in the alpha-blended image.
                    pixels[i] |= 0xFF000000;
                }
            }
        }

        out_width  = width;
        out_height = height;
        return img;
    }

    if (type == kPointerShapeMonochrome) {
        if (pitch == 0 || width == 0 || height < 2) return {};
        uint32_t out_h = height / 2;
        size_t bytes = (size_t)pitch * out_h;
        if (bytes * 2 > data_len) return {};

        std::vector<uint8_t> img((size_t)width * out_h * 4);
        uint32_t* pixel_data = (uint32_t*)img.data();
        const uint8_t* and_mask = data;
        const uint8_t* xor_mask = data + bytes;

        size_t total_pixels = (size_t)width * out_h;
        size_t pixel_index = 0;
        for (size_t b = 0; b < bytes && pixel_index < total_pixels; ++b) {
            uint8_t and_byte = and_mask[b];
            uint8_t xor_byte = xor_mask[b];
            for (int bit = 7; bit >= 0 && pixel_index < total_pixels; --bit) {
                uint32_t mask = 1u << bit;
                int color_type = ((and_byte & mask) ? 1 : 0) + ((xor_byte & mask) ? 2 : 0);
                uint32_t pixel;
                switch (color_type) {
                    case 0:  pixel = black;       break; // opaque black
                    case 2:  pixel = white;       break; // opaque white
                    default: pixel = transparent; break; // screen color / inverse (XOR-only)
                }
                pixel_data[pixel_index++] = pixel;
            }
        }

        out_width  = width;
        out_height = out_h;
        return img;
    }

    return {};
}

// Ports Sunshine's make_cursor_xor_image: builds the image drawn with invert
// blending. White pixels invert the screen underneath ("inverse of screen"
// regions of monochrome/masked-color cursors); transparent pixels leave it
// unchanged. COLOR cursors need no XOR pass and return empty.
static std::vector<uint8_t> build_cursor_xor_image(
    const uint8_t* data, size_t data_len,
    uint32_t type, uint32_t width, uint32_t height, uint32_t pitch,
    uint32_t& out_width, uint32_t& out_height)
{
    constexpr uint32_t inverted    = 0xFFFFFFFF;
    constexpr uint32_t transparent = 0x00000000;

    out_width  = 0;
    out_height = 0;

    if (type == kPointerShapeColor) return {};

    if (type == kPointerShapeMaskedColor) {
        if (pitch == 0 || width == 0 || height == 0) return {};
        if ((size_t)pitch * height > data_len) return {};

        std::vector<uint8_t> img((size_t)width * height * 4);
        for (uint32_t y = 0; y < height; ++y) {
            memcpy(img.data() + (size_t)y * width * 4, data + (size_t)y * pitch, (size_t)width * 4);
        }

        uint32_t* pixels = (uint32_t*)img.data();
        for (size_t i = 0; i < (size_t)width * height; ++i) {
            uint8_t alpha = (uint8_t)((pixels[i] >> 24) & 0xFF);
            if (alpha == 0xFF) {
                // XOR-blended as is.
            } else {
                // Handled by build_cursor_alpha_image — transparent here.
                pixels[i] = transparent;
            }
        }

        out_width  = width;
        out_height = height;
        return img;
    }

    if (type == kPointerShapeMonochrome) {
        if (pitch == 0 || width == 0 || height < 2) return {};
        uint32_t out_h = height / 2;
        size_t bytes = (size_t)pitch * out_h;
        if (bytes * 2 > data_len) return {};

        std::vector<uint8_t> img((size_t)width * out_h * 4);
        uint32_t* pixel_data = (uint32_t*)img.data();
        const uint8_t* and_mask = data;
        const uint8_t* xor_mask = data + bytes;

        size_t total_pixels = (size_t)width * out_h;
        size_t pixel_index = 0;
        for (size_t b = 0; b < bytes && pixel_index < total_pixels; ++b) {
            uint8_t and_byte = and_mask[b];
            uint8_t xor_byte = xor_mask[b];
            for (int bit = 7; bit >= 0 && pixel_index < total_pixels; --bit) {
                uint32_t mask = 1u << bit;
                int color_type = ((and_byte & mask) ? 1 : 0) + ((xor_byte & mask) ? 2 : 0);
                // case 3 = inverse of screen; everything else handled by the alpha image.
                pixel_data[pixel_index++] = (color_type == 3) ? inverted : transparent;
            }
        }

        out_width  = width;
        out_height = out_h;
        return img;
    }

    return {};
}

// Lazily (re)creates a Texture2D sized to width x height, optionally with a
// render-target view, releasing and recreating it if it already exists at a
// different size. A topology/resolution change mid-session (e.g. the Phase 5
// virtual-display swap) would otherwise leave a texture created at the old
// size: CopyResource into it silently no-ops on a size mismatch, so it keeps
// whatever stale (possibly cursor-stamped) content it last held.
static bool EnsureSizedTexture(ID3D11Texture2D** tex, ID3D11RenderTargetView** rtv, int width, int height, UINT bindFlags, DXGI_FORMAT format = DXGI_FORMAT_B8G8R8A8_UNORM) {
    if (*tex) {
        D3D11_TEXTURE2D_DESC existing = {};
        (*tex)->GetDesc(&existing);
        // Must match on ALL three: width, height, AND format. A same-resolution
        // SDR→HDR session switch keeps the same dimensions but needs to change
        // from BGRA8 to R16G16B16A16_FLOAT. Without the format check,
        // CopyResource(BGRA8_tex, FP16_src) silently no-ops → stale content →
        // VideoProcessorBlt reads wrong data → encode_frame returns 0 bytes.
        if ((int)existing.Width == width && (int)existing.Height == height && existing.Format == format) return true;

        if (rtv && *rtv) { (*rtv)->Release(); *rtv = nullptr; }
        (*tex)->Release();
        *tex = nullptr;
    }

    D3D11_TEXTURE2D_DESC desc = {};
    desc.Width            = width;
    desc.Height           = height;
    desc.MipLevels        = 1;
    desc.ArraySize        = 1;
    desc.Format           = format;
    desc.SampleDesc.Count = 1;
    desc.Usage            = D3D11_USAGE_DEFAULT;
    desc.BindFlags        = bindFlags;

    HRESULT hr = g_device->CreateTexture2D(&desc, nullptr, tex);
    if (FAILED(hr)) return false;

    if (rtv) {
        hr = g_device->CreateRenderTargetView(*tex, nullptr, rtv);
        if (FAILED(hr)) {
            (*tex)->Release();
            *tex = nullptr;
            return false;
        }
    }
    return true;
}

// Draws the current cursor texture onto g_compositeTex at (g_cursorX, g_cursorY),
// alpha-blended. The viewport — not a per-vertex transform — positions and
// sizes the draw, matching Sunshine's blend_cursor approach.
static void DrawCursorOverlay() {
    g_context->IASetPrimitiveTopology(D3D11_PRIMITIVE_TOPOLOGY_TRIANGLELIST);
    g_context->IASetInputLayout(nullptr);
    g_context->VSSetShader(g_cursorVS, nullptr, 0);
    g_context->PSSetShader(g_cursorPS, nullptr, 0);
    g_context->PSSetSamplers(0, 1, &g_cursorSampler);
    g_context->OMSetRenderTargets(1, &g_compositeRTV, nullptr);

    D3D11_VIEWPORT vp = {};
    vp.TopLeftX = (float)g_cursorX;
    vp.TopLeftY = (float)g_cursorY;
    vp.Width    = (float)g_cursorTexW;
    vp.Height   = (float)g_cursorTexH;
    vp.MinDepth = 0.0f;
    vp.MaxDepth = 1.0f;
    g_context->RSSetViewports(1, &vp);

    if (g_cursorSRV) {
        // Alpha-blended pass.
        g_context->OMSetBlendState(g_cursorBlend, nullptr, 0xFFFFFFFF);
        g_context->PSSetShaderResources(0, 1, &g_cursorSRV);
        g_context->Draw(3, 0);
    }

    if (g_cursorXorSRV) {
        // Invert pass for "inverse of screen" pixels, without touching alpha
        // (Sunshine masks alpha out via the 0x00FFFFFF sample mask).
        g_context->OMSetBlendState(g_cursorBlendInvert, nullptr, 0x00FFFFFF);
        g_context->PSSetShaderResources(0, 1, &g_cursorXorSRV);
        g_context->Draw(3, 0);
    }

    // Unbind so the Video Processor (and next frame's draw) start clean.
    ID3D11ShaderResourceView* nullSRV = nullptr;
    g_context->PSSetShaderResources(0, 1, &nullSRV);
    ID3D11RenderTargetView* nullRTV = nullptr;
    g_context->OMSetRenderTargets(1, &nullRTV, nullptr);
    g_context->OMSetBlendState(nullptr, nullptr, 0xFFFFFFFF);
    g_context->RSSetViewports(0, nullptr);
}

// ==================== CURSOR SHAPE / POSITION UPDATES ====================
// Called from the capture loop when DXGI_OUTDUPL_FRAME_INFO.PointerShapeBufferSize > 0
// — i.e. only when the cursor's shape actually changed, not every frame.
// Uploads one cursor image as an immutable BGRA texture + SRV. Empty images
// leave the texture null (that blend pass is skipped).
static bool UploadCursorImage(
    const std::vector<uint8_t>& img, uint32_t w, uint32_t h,
    ID3D11Texture2D** tex, ID3D11ShaderResourceView** srv)
{
    if (img.empty() || w == 0 || h == 0) return true;

    D3D11_TEXTURE2D_DESC tdesc = {};
    tdesc.Width            = w;
    tdesc.Height           = h;
    tdesc.MipLevels        = 1;
    tdesc.ArraySize        = 1;
    tdesc.Format           = DXGI_FORMAT_B8G8R8A8_UNORM;
    tdesc.SampleDesc.Count = 1;
    tdesc.Usage            = D3D11_USAGE_IMMUTABLE;
    tdesc.BindFlags        = D3D11_BIND_SHADER_RESOURCE;

    D3D11_SUBRESOURCE_DATA sub = {};
    sub.pSysMem     = img.data();
    sub.SysMemPitch = w * 4;

    HRESULT hr = g_device->CreateTexture2D(&tdesc, &sub, tex);
    if (FAILED(hr)) return false;

    hr = g_device->CreateShaderResourceView(*tex, nullptr, srv);
    if (FAILED(hr)) {
        (*tex)->Release();
        *tex = nullptr;
        return false;
    }
    return true;
}

extern "C" __declspec(dllexport) int UpdateCursorShape(
    const uint8_t* data, int data_len,
    uint32_t type, uint32_t width, uint32_t height, uint32_t pitch)
{
    if (!g_device) return -1;

    uint32_t alpha_w = 0, alpha_h = 0, xor_w = 0, xor_h = 0;
    std::vector<uint8_t> alpha_img = build_cursor_alpha_image(data, (size_t)data_len, type, width, height, pitch, alpha_w, alpha_h);
    std::vector<uint8_t> xor_img   = build_cursor_xor_image(data, (size_t)data_len, type, width, height, pitch, xor_w, xor_h);

    if (g_cursorSRV)    { g_cursorSRV->Release();    g_cursorSRV    = nullptr; }
    if (g_cursorTex)    { g_cursorTex->Release();    g_cursorTex    = nullptr; }
    if (g_cursorXorSRV) { g_cursorXorSRV->Release(); g_cursorXorSRV = nullptr; }
    if (g_cursorXorTex) { g_cursorXorTex->Release(); g_cursorXorTex = nullptr; }
    g_cursorTexW = 0;
    g_cursorTexH = 0;

    if (alpha_img.empty() && xor_img.empty()) {
        // Unsupported/empty shape — cursor stays hidden until the next shape update.
        return 0;
    }

    if (!UploadCursorImage(alpha_img, alpha_w, alpha_h, &g_cursorTex, &g_cursorSRV)) return -2;
    if (!UploadCursorImage(xor_img, xor_w, xor_h, &g_cursorXorTex, &g_cursorXorSRV)) return -3;

    // Both images (when present) share the shape's dimensions.
    g_cursorTexW = alpha_img.empty() ? xor_w : alpha_w;
    g_cursorTexH = alpha_img.empty() ? xor_h : alpha_h;
    return 0;
}

// Called every frame with DXGI_OUTDUPL_FRAME_INFO.PointerPosition.
extern "C" __declspec(dllexport) void UpdateCursorPosition(int x, int y, int visible) {
    g_cursorX       = x;
    g_cursorY       = y;
    g_cursorVisible = visible != 0;
}

// ==================== HDR METADATA ====================

// Serialises g_masteringDisplay / g_contentLightLevel into raw big-endian HEVC SEI
// payload bytes. HEVC spec D.2.28 (MDCV, type 137) = 24 bytes G/B/R primaries +
// white point + luminance. HEVC spec D.2.35 (MaxCLL, type 144) = 4 bytes.
// This matches what FFmpeg packs internally before calling NVENC seiPayloadArray.
static void BuildHdrSeiPayloads() {
    auto be16 = [](uint8_t* b, uint16_t v) {
        b[0] = (uint8_t)(v >> 8); b[1] = (uint8_t)v;
    };
    auto be32 = [](uint8_t* b, uint32_t v) {
        b[0] = (uint8_t)(v >> 24); b[1] = (uint8_t)(v >> 16);
        b[2] = (uint8_t)(v >>  8); b[3] = (uint8_t)v;
    };
    // MDCV: G, B, R primaries (HEVC D.2.28 order), white point, max/min luminance
    be16(g_mdcvSeiBytes +  0, g_masteringDisplay.g.x);
    be16(g_mdcvSeiBytes +  2, g_masteringDisplay.g.y);
    be16(g_mdcvSeiBytes +  4, g_masteringDisplay.b.x);
    be16(g_mdcvSeiBytes +  6, g_masteringDisplay.b.y);
    be16(g_mdcvSeiBytes +  8, g_masteringDisplay.r.x);
    be16(g_mdcvSeiBytes + 10, g_masteringDisplay.r.y);
    be16(g_mdcvSeiBytes + 12, g_masteringDisplay.whitePoint.x);
    be16(g_mdcvSeiBytes + 14, g_masteringDisplay.whitePoint.y);
    be32(g_mdcvSeiBytes + 16, g_masteringDisplay.maxLuma);
    be32(g_mdcvSeiBytes + 20, g_masteringDisplay.minLuma);
    g_hdrSeiPayloads[0] = { 24, 137, g_mdcvSeiBytes };

    // MaxCLL: MaxCLL (u16), MaxFALL (u16)
    be16(g_cllSeiBytes + 0, g_contentLightLevel.maxContentLightLevel);
    be16(g_cllSeiBytes + 2, g_contentLightLevel.maxPicAverageLightLevel);
    g_hdrSeiPayloads[1] = { 4, 144, g_cllSeiBytes };
}

// Fills g_masteringDisplay / g_contentLightLevel from standard BT.2020 primaries
// (constant) + nova.toml [hdr] luminance parameters (operator-tunable via
// SetHdrMetadata), then serialises to SEI bytes via BuildHdrSeiPayloads().
static void BuildHdrMetadata() {
    // BT.2020 primaries in units of 1/50000 (HEVC D.2.28, G/B/R order).
    // These are defined by the standard — they never vary between panels.
    g_masteringDisplay.g          = { 8500,  39850 }; // G(0.170, 0.797)
    g_masteringDisplay.b          = { 6550,   2300 }; // B(0.131, 0.046)
    g_masteringDisplay.r          = { 35400, 14600 }; // R(0.708, 0.292)
    g_masteringDisplay.whitePoint = { 15635, 16450 }; // D65(0.3127, 0.3290)
    g_masteringDisplay.minLuma    = 500;               // 0.05 nit × 10000 (typ. OLED floor)
    // Panel-specific luminance from nova.toml [hdr]: default 1000 nit.
    g_masteringDisplay.maxLuma    = (uint32_t)g_hdrMaxLuminanceNits * 10000;
    // Content Light Level (HEVC D.2.35): tunable for the content being streamed.
    g_contentLightLevel.maxContentLightLevel    = g_hdrMaxCllNits;
    g_contentLightLevel.maxPicAverageLightLevel = g_hdrMaxFallNits;
    g_hdrMetadataReady = true;
    BuildHdrSeiPayloads();
}

// Called from Rust (encoder::set_hdr_metadata) right after loading nova.toml,
// before the first InitEncoder.  Safe to call even when no encoder is active.
extern "C" __declspec(dllexport) void SetHdrMetadata(
    uint32_t max_luminance_nits, uint32_t max_cll_nits, uint32_t max_fall_nits)
{
    g_hdrMaxLuminanceNits = (uint16_t)max_luminance_nits;
    g_hdrMaxCllNits       = (uint16_t)max_cll_nits;
    g_hdrMaxFallNits      = (uint16_t)max_fall_nits;
    ShimLog("[Shim] HDR metadata: maxLuma=%u nit  MaxCLL=%u nit  MaxFALL=%u nit\n",
        max_luminance_nits, max_cll_nits, max_fall_nits);
}

// ==================== INIT COLOR CONVERSION ====================
extern "C" __declspec(dllexport) int InitColorConversion(ID3D11Device* device, int width, int height, bool is_hdr, int fps) {
    g_isHdr      = is_hdr;
    g_encWidth   = (UINT)width;
    g_encHeight  = (UINT)height;
    g_captureFmt = is_hdr ? DXGI_FORMAT_R16G16B16A16_FLOAT : DXGI_FORMAT_B8G8R8A8_UNORM;
    // Force the next EncodeFrame to re-read the source texture's real geometry
    // and recompute the scale rect — the capture may be a completely different
    // size/format from this encoder (see the g_capWidth block's comment).
    g_lastSrcTex = nullptr;
    UpdateScaleRect();
    if (!device || !g_context) {
        ShimLog("❌ InitColorConversion: device=%p context=%p — null pointer (Session 0 D3D11 failure?)\n",
            device, g_context);
        return -1;
    }

    ShimLog("🔧 InitColorConversion: %dx%d  is_hdr=%d  fps=%d\n", width, height, (int)is_hdr, fps);

    HRESULT hr = device->QueryInterface(__uuidof(ID3D11VideoDevice), (void**)&g_videoDevice);
    if (FAILED(hr)) {
        ShimLog("❌ QueryInterface(ID3D11VideoDevice) FAILED: HRESULT=0x%08X\n"
                "   In Session 0 the D3D11 video device is often unavailable.\n"
                "   Nova must run as the logged-on user, not as a SYSTEM service.\n",
                (unsigned)hr);
        return -2;
    }

    hr = g_context->QueryInterface(__uuidof(ID3D11VideoContext), (void**)&g_videoContext);
    if (FAILED(hr)) {
        ShimLog("❌ QueryInterface(ID3D11VideoContext) FAILED: HRESULT=0x%08X\n", (unsigned)hr);
        return -3;
    }

    // Zero-copy handoff: rather than converting BGRA -> NV12 into our own
    // texture and then CopyResource-ing that into NVENC's input buffer, point
    // the Video Processor's output view directly at the ID3D11Texture2D NVENC
    // already allocated and registered for encoding. InitEncoder() runs before
    // this function (see encoder.rs's Encoder::new()) and its CreateEncoder()
    // call synchronously calls AllocateInputBuffers(), so g_nvEncoder's input
    // buffer exists by now. With frameIntervalP=1/lookahead=0/no extra output
    // delay, NVENC uses a single input buffer, so the same texture returned
    // here is reused for every frame.
    if (!g_nvEncoder) return -8;
    const NvEncInputFrame* encoderInputFrame = g_nvEncoder->GetNextInputFrame();
    if (!encoderInputFrame || !encoderInputFrame->inputPtr) return -9;
    ID3D11Texture2D* nvencInputTex = (ID3D11Texture2D*)encoderInputFrame->inputPtr;

    // ── Verify NVENC staging texture format ───────────────────────────────────
    // AllocateInputBuffers creates this texture with GetD3D11Format(GetPixelFormat()).
    // For is_hdr=true: NV_ENC_BUFFER_FORMAT_YUV420_10BIT → DXGI_FORMAT_P010 (0x68).
    // For is_hdr=false: NV_ENC_BUFFER_FORMAT_NV12        → DXGI_FORMAT_NV12 (0x67).
    {
        D3D11_TEXTURE2D_DESC nvencDesc = {};
        nvencInputTex->GetDesc(&nvencDesc);
        DXGI_FORMAT expectedFmt = is_hdr ? DXGI_FORMAT_P010 : DXGI_FORMAT_NV12;
        if (nvencDesc.Format == expectedFmt) {
            ShimLog("✅ NVENC input texture: %dx%d format=0x%X (%s) — correct\n",
                nvencDesc.Width, nvencDesc.Height, (unsigned)nvencDesc.Format,
                is_hdr ? "YUV420_10BIT/P010" : "NV12");
        } else {
            ShimLog("❌ NVENC input texture format MISMATCH: got=0x%X expected=0x%X "
                   "(%s) — image will be corrupted!\n",
                   (unsigned)nvencDesc.Format, (unsigned)expectedFmt,
                   is_hdr ? "wanted P010=0x68" : "wanted NV12=103");
        }
    }

    UINT vp_fps = (fps > 0) ? (UINT)fps : 60;
    D3D11_VIDEO_PROCESSOR_CONTENT_DESC contentDesc = {};
    contentDesc.InputFrameFormat            = D3D11_VIDEO_FRAME_FORMAT_PROGRESSIVE;
    contentDesc.InputFrameRate.Numerator    = vp_fps;
    contentDesc.InputFrameRate.Denominator  = 1;
    contentDesc.InputWidth                  = width;
    contentDesc.InputHeight                 = height;
    contentDesc.OutputWidth                 = width;
    contentDesc.OutputHeight                = height;
    contentDesc.OutputFrameRate.Numerator   = vp_fps;
    contentDesc.OutputFrameRate.Denominator = 1;
    contentDesc.Usage                       = D3D11_VIDEO_USAGE_PLAYBACK_NORMAL;

    hr = g_videoDevice->CreateVideoProcessorEnumerator(&contentDesc, &g_vpEnum);
    if (FAILED(hr)) {
        ShimLog("❌ CreateVideoProcessorEnumerator FAILED: HRESULT=0x%08X\n"
                "   This commonly fails in Windows Session 0 (service account without GPU access).\n"
                "   Error 0x887A0004 = DXGI_ERROR_DEVICE_REMOVED  "
                "   0x80070005 = E_ACCESSDENIED (Session 0)\n",
                (unsigned)hr);
        return -5;
    }

    hr = g_videoDevice->CreateVideoProcessor(g_vpEnum, 0, &g_vp);
    if (FAILED(hr)) {
        ShimLog("❌ CreateVideoProcessor FAILED: HRESULT=0x%08X\n", (unsigned)hr);
        return -6;
    }

    // HDR: CS writes directly into g_hdrP010Tex; CopyResource feeds NVENC. VP is unused.
    // SDR: VP output view on NVENC's NV12 texture — VideoProcessorBlt writes here zero-copy.
    // Cache the NVENC input texture for both paths.
    g_nvencInputTex = nvencInputTex; // borrowed — do NOT AddRef or Release

    // ── Compile the YUV conversion shaders (once per process) ────────────────
    // Apollo-style: typed RTV draws replace both VideoProcessorBlt (SDR) and
    // the CS+UAV path (HDR).  RTVs with typed planar formats (R8_UNORM / R8G8_UNORM
    // on NV12; R16_UNORM / R16G16_UNORM on P010) are supported on all NVIDIA
    // D3D11.1+ hardware, unlike optional typed-UAV-store formats which silently
    // produce zeros when unsupported — the root cause of the green-screen bug.
    if (!g_yuvVS) {
        auto compile_shader = [&](const char* entry, const char* profile,
                                  ID3DBlob** out) -> bool {
            ID3DBlob* err = nullptr;
            HRESULT h = D3DCompile(kYuvShaderSrc, strlen(kYuvShaderSrc),
                                   nullptr, nullptr, nullptr,
                                   entry, profile, 0, 0, out, &err);
            if (FAILED(h)) {
                if (err) { ShimLog("❌ Shader %s error: %s\n", entry,
                                  (char*)err->GetBufferPointer()); err->Release(); }
                return false;
            }
            if (err) err->Release();
            return true;
        };

        ID3DBlob *vsBlob=nullptr, *sdrYBlob=nullptr, *sdrUVBlob=nullptr,
                 *hdrYBlob=nullptr, *hdrUVBlob=nullptr,
                 *s2hYBlob=nullptr, *s2hUVBlob=nullptr,
                 *h2sYBlob=nullptr, *h2sUVBlob=nullptr;
        bool ok = compile_shader("vs_main",       "vs_5_0", &vsBlob)
               && compile_shader("ps_sdr_y",      "ps_5_0", &sdrYBlob)
               && compile_shader("ps_sdr_uv",     "ps_5_0", &sdrUVBlob)
               && compile_shader("ps_hdr_y",      "ps_5_0", &hdrYBlob)
               && compile_shader("ps_hdr_uv",     "ps_5_0", &hdrUVBlob)
               && compile_shader("ps_sdr2hdr_y",  "ps_5_0", &s2hYBlob)
               && compile_shader("ps_sdr2hdr_uv", "ps_5_0", &s2hUVBlob)
               && compile_shader("ps_hdr2sdr_y",  "ps_5_0", &h2sYBlob)
               && compile_shader("ps_hdr2sdr_uv", "ps_5_0", &h2sUVBlob);

        if (ok) {
            device->CreateVertexShader(vsBlob->GetBufferPointer(),
                                       vsBlob->GetBufferSize(), nullptr, &g_yuvVS);
            device->CreatePixelShader(sdrYBlob->GetBufferPointer(),
                                      sdrYBlob->GetBufferSize(), nullptr, &g_sdrYPS);
            device->CreatePixelShader(sdrUVBlob->GetBufferPointer(),
                                      sdrUVBlob->GetBufferSize(), nullptr, &g_sdrUVPS);
            device->CreatePixelShader(hdrYBlob->GetBufferPointer(),
                                      hdrYBlob->GetBufferSize(), nullptr, &g_hdrYPS);
            device->CreatePixelShader(hdrUVBlob->GetBufferPointer(),
                                      hdrUVBlob->GetBufferSize(), nullptr, &g_hdrUVPS);
            device->CreatePixelShader(s2hYBlob->GetBufferPointer(),
                                      s2hYBlob->GetBufferSize(), nullptr, &g_sdr2hdrYPS);
            device->CreatePixelShader(s2hUVBlob->GetBufferPointer(),
                                      s2hUVBlob->GetBufferSize(), nullptr, &g_sdr2hdrUVPS);
            device->CreatePixelShader(h2sYBlob->GetBufferPointer(),
                                      h2sYBlob->GetBufferSize(), nullptr, &g_hdr2sdrYPS);
            device->CreatePixelShader(h2sUVBlob->GetBufferPointer(),
                                      h2sUVBlob->GetBufferSize(), nullptr, &g_hdr2sdrUVPS);
            ShimLog("✅ YUV conversion shaders compiled (SDR BT.709 lim-range, HDR BT.2020 PQ "
                    "full-range, + SDR↔HDR cross-conversions for capture/session mismatches)\n");
        } else {
            ShimLog("❌ YUV shader compilation failed — video output will be corrupted\n");
        }
        if (vsBlob)    vsBlob->Release();
        if (sdrYBlob)  sdrYBlob->Release();
        if (sdrUVBlob) sdrUVBlob->Release();
        if (hdrYBlob)  hdrYBlob->Release();
        if (hdrUVBlob) hdrUVBlob->Release();
        if (s2hYBlob)  s2hYBlob->Release();
        if (s2hUVBlob) s2hUVBlob->Release();
        if (h2sYBlob)  h2sYBlob->Release();
        if (h2sUVBlob) h2sUVBlob->Release();
    }

    // ── Create typed RTVs on the NVENC input texture (SDR) ───────────────────
    // D3D11 selects the plane by format: R8_UNORM → plane 0 (Y), R8G8_UNORM → plane 1 (UV).
    // The NV12 texture was created by NvEncoderD3D11 with D3D11_BIND_RENDER_TARGET. ✓
    if (!is_hdr) {
        D3D11_RENDER_TARGET_VIEW_DESC rtvDesc = {};
        rtvDesc.ViewDimension      = D3D11_RTV_DIMENSION_TEXTURE2D;
        rtvDesc.Texture2D.MipSlice = 0;

        if (g_nv12YRtv)  { g_nv12YRtv->Release();  g_nv12YRtv  = nullptr; }
        if (g_nv12UVRtv) { g_nv12UVRtv->Release(); g_nv12UVRtv = nullptr; }

        rtvDesc.Format = DXGI_FORMAT_R8_UNORM;   // Y plane
        hr = device->CreateRenderTargetView(nvencInputTex, &rtvDesc, &g_nv12YRtv);
        if (FAILED(hr)) { ShimLog("❌ NV12 Y RTV failed: 0x%08X\n", (unsigned)hr); return -10; }

        rtvDesc.Format = DXGI_FORMAT_R8G8_UNORM; // UV plane
        hr = device->CreateRenderTargetView(nvencInputTex, &rtvDesc, &g_nv12UVRtv);
        if (FAILED(hr)) { ShimLog("❌ NV12 UV RTV failed: 0x%08X\n", (unsigned)hr); return -11; }

        ShimLog("✅ NV12 typed RTVs created (R8_UNORM Y, R8G8_UNORM UV) — Apollo-style SDR path\n");
    }

    // ── Create P010 typed RTVs directly on the NVENC input texture (HDR) ───────
    // Write directly into the NVENC P010 surface — same pattern as NV12/SDR above.
    // The intermediate g_hdrP010Tex + CopyResource approach was the bug: D3D11's
    // CopyResource for P010 only guaranteed the Y subresource on some NVIDIA drivers,
    // leaving the UV subresource zeroed (all-zero full-range UV → green bottom half).
    // Drawing straight into nvencInputTex eliminates the copy entirely.
    // nvencInputTex was created by NvEncoderD3D11 with D3D11_BIND_RENDER_TARGET. ✓
    if (is_hdr) {
        if (g_p010YRtv)  { g_p010YRtv->Release();  g_p010YRtv  = nullptr; }
        if (g_p010UVRtv) { g_p010UVRtv->Release(); g_p010UVRtv = nullptr; }

        D3D11_RENDER_TARGET_VIEW_DESC rtvDesc = {};
        rtvDesc.ViewDimension      = D3D11_RTV_DIMENSION_TEXTURE2D;
        rtvDesc.Texture2D.MipSlice = 0;

        rtvDesc.Format = DXGI_FORMAT_R16_UNORM;    // plane 0 → Y
        hr = device->CreateRenderTargetView(nvencInputTex, &rtvDesc, &g_p010YRtv);
        if (FAILED(hr)) { ShimLog("❌ P010 Y RTV on NVENC tex failed: 0x%08X\n", (unsigned)hr); return -12; }

        rtvDesc.Format = DXGI_FORMAT_R16G16_UNORM; // plane 1 → UV
        hr = device->CreateRenderTargetView(nvencInputTex, &rtvDesc, &g_p010UVRtv);
        if (FAILED(hr)) { ShimLog("❌ P010 UV RTV on NVENC tex failed: 0x%08X\n", (unsigned)hr); return -13; }

        ShimLog("✅ P010 RTVs created directly on NVENC input tex (%dx%d) — no intermediate, no CopyResource\n",
               width, height);
    }

    // Tone-mapping constants (b0) — the SDR white level the conversion shaders
    // read. Recreated per session alongside the rest of the pipeline; marked
    // dirty so the first frame uploads the current value.
    if (!g_toneMapCB) {
        D3D11_BUFFER_DESC cbDesc = {};
        cbDesc.ByteWidth      = sizeof(ToneMapParams);
        cbDesc.Usage          = D3D11_USAGE_DEFAULT;
        cbDesc.BindFlags      = D3D11_BIND_CONSTANT_BUFFER;
        if (FAILED(device->CreateBuffer(&cbDesc, nullptr, &g_toneMapCB))) {
            ShimLog("⚠️  Tone-map constant buffer creation failed — SDR↔HDR conversions "
                    "will use the compiled-in default white level\n");
        }
    }
    g_sdrWhiteDirty.store(true);

    if (!InitCursorPipeline(device)) {
        ShimLog("⚠️  Cursor compositing pipeline failed to initialize — stream will have no cursor\n");
    }

    return 0;
}

// ==================== OPEN + INIT ====================
extern "C" __declspec(dllexport) int OpenNvEncSession(void* d3d11_device, void** out_encoder) {
    if (!d3d11_device || !out_encoder) return -1;

    // Unbuffer CRT stdout so ShimLog output appears in the log immediately
    // even if the process is killed without a clean CRT shutdown.
    setvbuf(stdout, nullptr, _IONBF, 0);

    // ── Session 0 diagnostic ──────────────────────────────────────────────────
    // D3D11CreateDevice itself succeeds in Session 0, but DXGI output
    // duplication, the D3D11 Video Processor, and Windows Graphics Capture
    // all require an interactive session.  Log session info up front so
    // the log tells us immediately whether we're in the wrong session.
    DWORD session = WTSGetActiveConsoleSessionId();
    DWORD current = 0;
    ProcessIdToSessionId(GetCurrentProcessId(), &current);
    ShimLog("[Shim] OpenNvEncSession  PID=%lu  CurrentSession=%lu  ActiveConsoleSession=%lu\n",
        GetCurrentProcessId(), current, session);
    if (current == 0) {
        ShimLog("[Shim] ⚠️  Running in Session 0 (Windows Service isolation).\n"
                "[Shim]    DXGI Desktop Duplication and the D3D11 Video Processor are NOT\n"
                "[Shim]    available from Session 0 — expect green/smeared frames.\n"
                "[Shim]    Fix: run Nova as the logged-on user (Task Scheduler / tray app)\n"
                "[Shim]    rather than as a SYSTEM service, or use a session-migration shim.\n");
    }

    g_device = (ID3D11Device*)d3d11_device;
    g_device->AddRef();
    g_device->GetImmediateContext(&g_context);

    // Log the DXGI adapter name so we know which GPU is being used.
    {
        IDXGIDevice* dxgiDev = nullptr;
        if (SUCCEEDED(g_device->QueryInterface(__uuidof(IDXGIDevice), (void**)&dxgiDev))) {
            IDXGIAdapter* adapter = nullptr;
            if (SUCCEEDED(dxgiDev->GetAdapter(&adapter))) {
                DXGI_ADAPTER_DESC desc = {};
                if (SUCCEEDED(adapter->GetDesc(&desc))) {
                    ShimLog("[Shim] D3D11 GPU adapter: %S  (VRAM: %zu MB)\n",
                        desc.Description, desc.DedicatedVideoMemory / (1024*1024));
                }
                adapter->Release();
            }
            dxgiDev->Release();
        }
    }

    ShimLog("✅ NVENC SESSION OPENED\n");
    *out_encoder = g_device;
    return 0;
}

// The NVENCSTATUS of the last failed InitEncoder (0 = the last one succeeded,
// or failed outside NVENC). Read by Rust (LastInitEncoderStatus) to tell "this
// configuration was refused" apart from "the driver behind this process is
// gone": NV_ENC_ERR_NO_ENCODE_DEVICE (1) from a process that opened NVENC fine
// earlier means the NVIDIA driver was replaced under it (live 2026-11-15), and
// only a fresh process loads the new one.
static int g_lastInitStatus = 0;

extern "C" __declspec(dllexport) int LastInitEncoderStatus() {
    return g_lastInitStatus;
}

extern "C" __declspec(dllexport) int InitEncoder(
    void* encoder, int width, int height, const char* codec,
    int bitrate_kbps, int fps, bool is_hdr)
{
    g_lastInitStatus = 0;
    if (!g_device) return -1;
    g_hdrMetadataReady = false;

    GUID codecGuid = NV_ENC_CODEC_H264_GUID;
    g_encoderCodec = 0;
    if (strcmp(codec, "hevc") == 0) {
        codecGuid = NV_ENC_CODEC_HEVC_GUID;
        g_encoderCodec = 1;
    } else if (strcmp(codec, "av1") == 0) {
        codecGuid = NV_ENC_CODEC_AV1_GUID;
        g_encoderCodec = 2;
    }
    g_isHdr = is_hdr;
    // Derived from the negotiated geometry, and read by all three codec
    // config blocks below plus InvalidateRefFramesOnEncodeThread's range check -- they must
    // never disagree, which is why it is computed exactly once, here.
    g_refFramesInDpb = dpb_depth_for_geometry(width, height, codecGuid, g_deepDpbAuthorized);
    // A shallow DPB cannot span a typical loss, so RFI's P-frame repair mostly
    // falls through to IDR -- and at 4K an on-demand IDR is both the most
    // expensive frame in the stream and one this client rarely asks for. Give
    // those sessions the rolling sweep back as a passive floor. See the
    // kIntraRefreshPeriod block for the measurement that brought it back.
    g_intraRefreshActive = g_intraRefreshAllowed
                        && (g_refFramesInDpb <= kShallowDpbForIntraRefresh);

    ShimLog("🔧 Initializing NVENC (%s%s @ %dx%d, %d Kbps, %d fps)...\n",
           codec, is_hdr ? "/HDR10" : "", width, height, bitrate_kbps, fps);

    try {
        // nExtraOutputDelay=0 eliminates the 3-frame pipeline buffer — zero-copy latency path.
        // HDR: YUV420_10BIT = DXGI_FORMAT_P010. Our CS outputs BT.2020 NCL PQ YCbCr 4:2:0
        // directly into P010 planes, bypassing NVENC's internal RGB→YCbCr converter (which
        // was hardwired to BT.709 coefficients regardless of the ABGR10 input format).
        // SDR: NV12 — VP still handles BGRA8→NV12 via VideoProcessorBlt.
        NV_ENC_BUFFER_FORMAT bufFmt = is_hdr ? NV_ENC_BUFFER_FORMAT_YUV420_10BIT
                                             : NV_ENC_BUFFER_FORMAT_NV12;
        ShimLog("ℹ️  NVENC buffer format: %s (bufFmt=%u) — AllocateInputBuffers will create "
               "DXGI_FORMAT_%s texture\n",
               is_hdr ? "YUV420_10BIT" : "NV12", (unsigned)bufFmt,
               is_hdr ? "P010 (0x68)" : "NV12 (103)");
        // bUseIVFContainer=false: the SDK sample class wraps AV1 output in an
        // IVF *file* container by default — a 32-byte "DKIF" file header on the
        // first packet and a 12-byte size+PTS header before EVERY frame. Those
        // bytes are not OBUs; Moonlight feeds the payload straight to the AV1
        // decoder, which rejects every frame (black screen, endless IDR
        // re-requests, bitrate-watchdog disconnect). H264/HEVC were unaffected
        // because the wrapper only engages for NV_ENC_CODEC_AV1_GUID.
        g_nvEncoder = new NvEncoderD3D11(g_device, width, height, bufFmt, 0,
                                         false, false, /*bUseIVFContainer=*/false);

        g_initParams = NV_ENC_INITIALIZE_PARAMS{ NV_ENC_INITIALIZE_PARAMS_VER };
        g_encConfig  = NV_ENC_CONFIG{ NV_ENC_CONFIG_VER };
        g_encoderFps = fps;
        NV_ENC_INITIALIZE_PARAMS& initializeParams = g_initParams;
        NV_ENC_CONFIG&            encodeConfig     = g_encConfig;
        initializeParams.encodeConfig              = &encodeConfig;

        // Sunshine's encoder recipe (src/nvenc/nvenc_base.cpp), ported
        // verbatim. The combination that keeps the picture artifact-free
        // WITHOUT any forced IDRs:
        //   - CBR at the full client bitrate: on a near-static desktop every
        //     P-frame has a large surplus bit budget, which the encoder
        //     spends re-encoding/refining blocks — motion-compensation
        //     residue (cursor ghost trails) is scrubbed within a few frames
        //     instead of persisting until a keyframe.
        //   - Infinite GOP: no periodic IDRs to blow the VBV and drag QP up.
        //     IDRs happen only on demand (new client / decoder request).
        //   - Single-frame VBV: every frame fits one transmission window —
        //     consistent frame pacing and no multi-frame quality "payback".
        const int preset     = g_nvencPreset.load();
        const int aqMode     = g_nvencAqMode.load();
        const int aqStrength = g_nvencAqStrength.load();
        g_nvEncoder->CreateDefaultEncoderParams(
            &initializeParams, codecGuid,
            PresetGuid(preset),
            NV_ENC_TUNING_INFO_ULTRA_LOW_LATENCY);

        // Framerate
        initializeParams.frameRateNum = fps;
        initializeParams.frameRateDen = 1;
        initializeParams.enablePTD    = 1; // driver picks P/I picture types

        encodeConfig.gopLength       = NVENC_INFINITE_GOPLENGTH;
        encodeConfig.frameIntervalP  = 1; // no B-frames (reorder latency)

        encodeConfig.rcParams.rateControlMode       = NV_ENC_PARAMS_RC_CBR;
        encodeConfig.rcParams.averageBitRate        = (uint32_t)bitrate_kbps * 1000;
        encodeConfig.rcParams.vbvBufferSize         = encodeConfig.rcParams.averageBitRate / (uint32_t)fps * kVbvFrames;
        encodeConfig.rcParams.zeroReorderDelay      = 1;
        encodeConfig.rcParams.enableLookahead       = 0;
        // Keep on-demand IDR frames the same size as P frames so they fit
        // the single-frame VBV instead of spiking it.
        encodeConfig.rcParams.lowDelayKeyFrameScale = 1;
        // Two-pass (quarter-res first pass): the preliminary pass catches
        // large motion vectors and enforces the strict single-frame VBV.
        encodeConfig.rcParams.multiPass             = NV_ENC_TWO_PASS_QUARTER_RESOLUTION;
        // Adaptive quantisation ([stream] nvenc_aq). Spatial AQ moves bits from
        // busy texture, where the eye forgives error, into flat areas, where
        // banding shows; temporal AQ favours blocks that later frames keep
        // referencing (static UI over motion). Both are off in Sunshine's
        // recipe. Temporal AQ is a per-GPU, per-codec capability: asked for
        // where it is not offered, it is dropped with a log line rather than
        // failing the session.
        bool temporalAq = (aqMode & kAqTemporal) != 0;
        if (temporalAq && !g_nvEncoder->GetCapabilityValue(codecGuid, NV_ENC_CAPS_SUPPORT_TEMPORAL_AQ)) {
            ShimLog("⚠️  NVENC: temporal AQ requested but not supported for %s on this GPU — off\n", codec);
            temporalAq = false;
        }
        encodeConfig.rcParams.enableAQ         = (aqMode & kAqSpatial) ? 1 : 0;
        encodeConfig.rcParams.aqStrength       = (aqMode & kAqSpatial) ? (uint32_t)aqStrength : 0;
        encodeConfig.rcParams.enableTemporalAQ = temporalAq ? 1 : 0;

        // Codec-specific: inline SPS/PPS on every IDR so Moonlight can recover
        // VUI color description must match the BT.709 limited-range NV12
        // surface produced by the D3D11 Video Processor (InitColorConversion)
        // — otherwise the decoder applies the wrong YUV->RGB matrix/range and
        // the picture comes out blocky/wrong-colored despite decoding fine.
        NV_ENC_CONFIG_H264_VUI_PARAMETERS vuiParams = {};
        vuiParams.videoSignalTypePresentFlag   = 1;
        vuiParams.videoFormat                  = NV_ENC_VUI_VIDEO_FORMAT_UNSPECIFIED;
        // CS outputs full-range [0,1] YCbCr; SDR VP outputs studio range.
        vuiParams.videoFullRangeFlag           = is_hdr ? 1 : 0;
        vuiParams.colourDescriptionPresentFlag = 1;
        vuiParams.bitstreamRestrictionFlag     = 1;
        if (is_hdr) {
            // BT.2020 / SMPTE ST 2084 (PQ) / BT.2020 non-constant luminance
            vuiParams.colourPrimaries         = NV_ENC_VUI_COLOR_PRIMARIES_BT2020;
            vuiParams.transferCharacteristics = NV_ENC_VUI_TRANSFER_CHARACTERISTIC_SMPTE2084;
            vuiParams.colourMatrix            = NV_ENC_VUI_MATRIX_COEFFS_BT2020_NCL;
        } else {
            vuiParams.colourPrimaries         = NV_ENC_VUI_COLOR_PRIMARIES_BT709;
            vuiParams.transferCharacteristics = NV_ENC_VUI_TRANSFER_CHARACTERISTIC_BT709;
            vuiParams.colourMatrix            = NV_ENC_VUI_MATRIX_COEFFS_BT709;
        }

        // LTR is only wired for H.264 and HEVC. AV1's config carries enableLTR
        // too, but AV1 is parked on this project pending a hardware decoder
        // that can keep up, and turning it on there would be untestable.
        const bool ltrCodec = (codecGuid == NV_ENC_CODEC_H264_GUID)
                           || (codecGuid == NV_ENC_CODEC_HEVC_GUID);
        const uint32_t maxLtr = (uint32_t)g_nvEncoder->GetCapabilityValue(
                                    codecGuid, NV_ENC_CAPS_NUM_MAX_LTR_FRAMES);
        g_ltrSupported = ltrCodec && maxLtr >= kLtrNumFrames
                      && g_refFramesInDpb > kLtrNumFrames;
        g_ltrActive    = kEnableLtr && g_ltrAllowed && g_ltrSupported;
        // Two L0 references arrived WITH LTR; without it, one, as before.
        const NV_ENC_NUM_REF_FRAMES numRefL0 =
            g_ltrActive ? NV_ENC_NUM_REF_FRAMES_2 : NV_ENC_NUM_REF_FRAMES_1;
        // Reset per session: a new encoder has an empty DPB, so every slot is
        // empty and the first mark should happen promptly rather than a full
        // interval away.
        g_ltrMarkInterval  = (uint32_t)(fps > 0 ? fps : 60) / kLtrMarkDivisor;
        if (g_ltrMarkInterval == 0) g_ltrMarkInterval = 1;
        g_ltrMarkCountdown = 1;
        g_ltrNextMarkIdx   = 0;
        for (uint32_t i = 0; i < kLtrNumFrames; ++i) g_ltrSlotFrame[i] = 0;
        g_ltrAckedFrame.store(0);
        g_ltrUsePending.store(0);
        g_lastFrameLtrRecovery.store(false);
        ShimLog("[LTR] Long-term references for %s: cap=%u slot(s), requested=%s, active=%s "
               "(%u LTR of %u DPB slots, mark every %u frames, numRefL0=%u)\n",
               codec, maxLtr,
               !kEnableLtr ? "OFF" : (g_ltrAllowed ? "ON" : "OFF for this session"),
               g_ltrActive ? "YES" : "no",
               kLtrNumFrames, g_refFramesInDpb, g_ltrMarkInterval, g_ltrActive ? 2u : 1u);
        if (codecGuid == NV_ENC_CODEC_H264_GUID) {
            encodeConfig.profileGUID = NV_ENC_H264_PROFILE_HIGH_GUID;
            auto& h264 = encodeConfig.encodeCodecConfig.h264Config;
            h264.repeatSPSPPS      = 1; // inline SPS/PPS on every IDR
            h264.idrPeriod         = NVENC_INFINITE_GOPLENGTH;
            h264.sliceMode         = 3;
            h264.sliceModeData     = 1; // single slice per frame
            h264.entropyCodingMode = NV_ENC_H264_ENTROPY_CODING_MODE_CABAC;
            // Deep DPB for reference-frame invalidation and for the long-term
            // references below, which are held inside this same budget.
            h264.maxNumRefFrames   = g_refFramesInDpb;
            // Two references, not one, whenever LTR is active (`numRefL0`
            // above; one otherwise). Every P-frame used to key off exactly the
            // frame before it, which is the most fragile arrangement possible:
            // lose that one frame and nothing else in the DPB can stand in --
            // which is also why reference invalidation kept collapsing into an
            // IDR. This does NOT change the DPB (maxNumRefFrames is untouched),
            // so the level the stream conforms to is unchanged; it only widens
            // what a single frame is allowed to reference.
            h264.numRefL0          = numRefL0;
            if (g_ltrActive) {
                h264.enableLTR    = 1;
                h264.ltrNumFrames = kLtrNumFrames;
                h264.ltrTrustMode = 0; // per-picture mode; see the LTR block above
            }
            // Filler data keeps CBR byte-accurate on static frames: NVENC pads
            // easy (low-motion) frames to the full bit budget rather than
            // under-spending and then over-correcting — eliminating the QP
            // oscillation that manifests as "pulsing" text.
            h264.enableFillerDataInsertion = kEnableFillerData ? 1 : 0;
            h264.h264VUIParameters = vuiParams;
            if (g_intraRefreshActive) {
                h264.enableIntraRefresh      = 1;
                h264.intraRefreshPeriod      = kIntraRefreshPeriod;
                h264.intraRefreshCnt         = kIntraRefreshCnt;
                h264.singleSliceIntraRefresh = 1;
            }
        } else if (codecGuid == NV_ENC_CODEC_HEVC_GUID) {
            encodeConfig.profileGUID = is_hdr ? NV_ENC_HEVC_PROFILE_MAIN10_GUID
                                              : NV_ENC_HEVC_PROFILE_MAIN_GUID;
            auto& hevc = encodeConfig.encodeCodecConfig.hevcConfig;
            hevc.inputBitDepth        = is_hdr ? NV_ENC_BIT_DEPTH_10 : NV_ENC_BIT_DEPTH_8;
            hevc.outputBitDepth       = is_hdr ? NV_ENC_BIT_DEPTH_10 : NV_ENC_BIT_DEPTH_8;
            // Disable NVENC's native HDR SEI auto-generator (silently ignored by driver).
            // SEI is injected manually via seiPayloadArray in EncodeFrame instead.
            hevc.outputMasteringDisplay = 0;
            hevc.outputMaxCll           = 0;
            hevc.repeatSPSPPS         = 1;
            hevc.idrPeriod            = NVENC_INFINITE_GOPLENGTH;
            hevc.sliceMode            = 3;
            hevc.sliceModeData        = 1;
            hevc.maxNumRefFramesInDPB = g_refFramesInDpb;
            // See the H.264 arm: two references instead of one, DPB unchanged.
            hevc.numRefL0             = numRefL0;
            if (g_ltrActive) {
                hevc.enableLTR    = 1;
                hevc.ltrNumFrames = kLtrNumFrames;
                hevc.ltrTrustMode = 0;
            }
            // Same filler-data rationale as H264: prevents CBR QP oscillation on static frames.
            hevc.enableFillerDataInsertion = kEnableFillerData ? 1 : 0;
            hevc.hevcVUIParameters    = vuiParams;
            if (is_hdr) {
                // Belt-and-suspenders: explicitly stamp HDR10 VUI as raw integer
                // values after the struct copy. Guards against any SDK version
                // where NV_ENC_CONFIG_HEVC_VUI_PARAMETERS diverges from the H264
                // typedef and the struct-by-value copy silently drops fields.
                hevc.hevcVUIParameters.videoSignalTypePresentFlag   = 1;
                hevc.hevcVUIParameters.videoFormat                  = NV_ENC_VUI_VIDEO_FORMAT_UNSPECIFIED;
                hevc.hevcVUIParameters.videoFullRangeFlag           = 1; // full-range CS output
                hevc.hevcVUIParameters.colourDescriptionPresentFlag = 1;
                hevc.hevcVUIParameters.colourPrimaries              = NV_ENC_VUI_COLOR_PRIMARIES_BT2020;
                hevc.hevcVUIParameters.transferCharacteristics      = NV_ENC_VUI_TRANSFER_CHARACTERISTIC_SMPTE2084;
                hevc.hevcVUIParameters.colourMatrix                 = NV_ENC_VUI_MATRIX_COEFFS_BT2020_NCL;
            }
            if (g_intraRefreshActive) {
                hevc.enableIntraRefresh      = 1;
                hevc.intraRefreshPeriod      = kIntraRefreshPeriod;
                hevc.intraRefreshCnt         = kIntraRefreshCnt;
                hevc.singleSliceIntraRefresh = 1;
            }
        } else if (codecGuid == NV_ENC_CODEC_AV1_GUID) {
            // AV1 had NO config block before — it ran on raw NVENC defaults,
            // which produced an undecodable stream on the client (black screen
            // even though frames encoded and IDRs were detected). These settings
            // mirror the H264/HEVC blocks and Sunshine's proven AV1 config.
            encodeConfig.profileGUID = NV_ENC_AV1_PROFILE_MAIN_GUID;
            auto& av1 = encodeConfig.encodeCodecConfig.av1Config;
            // Output the sequence header on every key frame — the AV1 analogue of
            // repeatSPSPPS. The decoder needs it to initialise, and it's what
            // rtp::av1_is_keyframe keys off for IDR marking.
            av1.repeatSeqHdr           = 1;
            av1.idrPeriod              = NVENC_INFINITE_GOPLENGTH; // on-demand IDR only
            // Low-overhead OBU stream (obu_has_size_field) — NOT Annex-B. This is
            // the format Moonlight's AV1 depacketizer/decoder expects; Annex-B
            // (temporal-unit length prefixes) would fail to decode.
            av1.outputAnnexBFormat     = 0;
            av1.chromaFormatIDC        = 1; // 4:2:0
            av1.enableBitstreamPadding = 1; // CBR filler on static frames (H264/HEVC parity)
            av1.inputBitDepth          = is_hdr ? NV_ENC_BIT_DEPTH_10 : NV_ENC_BIT_DEPTH_8;
            av1.outputBitDepth         = is_hdr ? NV_ENC_BIT_DEPTH_10 : NV_ENC_BIT_DEPTH_8;
            av1.maxNumRefFramesInDPB   = g_refFramesInDpb;
            av1.numFwdRefs             = NV_ENC_NUM_REF_FRAMES_1;
            // level/tier stay at the preset default (autoselect) — Apollo parity;
            // NVENC derives a correct seq_level_idx from resolution/fps/bitrate.
            // 4:2:0 chroma siting: horizontally collocated with luma (0,0),
            // between two vertical samples (Apollo sets the same).
            av1.chromaSamplePosition   = 1;
            if (is_hdr) {
                av1.colorPrimaries          = NV_ENC_VUI_COLOR_PRIMARIES_BT2020;
                av1.transferCharacteristics = NV_ENC_VUI_TRANSFER_CHARACTERISTIC_SMPTE2084;
                av1.matrixCoefficients      = NV_ENC_VUI_MATRIX_COEFFS_BT2020_NCL;
                av1.colorRange              = 1;
            } else {
                av1.colorPrimaries          = NV_ENC_VUI_COLOR_PRIMARIES_BT709;
                av1.transferCharacteristics = NV_ENC_VUI_TRANSFER_CHARACTERISTIC_BT709;
                av1.matrixCoefficients      = NV_ENC_VUI_MATRIX_COEFFS_BT709;
                av1.colorRange              = 0;
            }
            if (g_intraRefreshActive) {
                // AV1's repair path, and the reason this block exists.
                //
                // Nova runs AV1 with idrPeriod = NVENC_INFINITE_GOPLENGTH, and
                // RFI is inert for every Moonlight client measured so far (they
                // send 0x0302 IDR requests, never 0x0301 invalidations). Without
                // a rolling refresh that leaves AV1 with NO mechanism to repair a
                // broken reference chain: one lost tail packet corrupts the lower
                // part of the picture permanently, and it clears only if the
                // client happens to ask for an IDR. H264/HEVC take the identical
                // loss and scrub it within one sweep, which is exactly why the
                // corruption reads as AV1-specific rather than as packet loss.
                //
                // NOTE: there is deliberately no singleSliceIntraRefresh here.
                // That field exists only on NV_ENC_CONFIG_H264/HEVC — AV1 has no
                // slices, so its gradual refresh is expressed over TILES and the
                // knob does not exist on NV_ENC_CONFIG_AV1. Copying the H264
                // block wholesale does not compile; this three-field form is the
                // AV1 equivalent.
                av1.enableIntraRefresh  = 1;
                av1.intraRefreshPeriod  = kIntraRefreshPeriod;
                av1.intraRefreshCnt     = kIntraRefreshCnt;
            }
        }

        ShimLog("📊 NVENC RC config: CBR bitrate=%u vbvBufferSize=%u (%u frame VBV) gop=infinite "
                "preset=P%d/ULL AQ=%s%s%s\n",
               encodeConfig.rcParams.averageBitRate,
               encodeConfig.rcParams.vbvBufferSize, kVbvFrames, preset,
               encodeConfig.rcParams.enableAQ ? "spatial" : "",
               (encodeConfig.rcParams.enableAQ && temporalAq) ? "+" : "",
               temporalAq ? "temporal" : (encodeConfig.rcParams.enableAQ ? "" : "off"));
        if (encodeConfig.rcParams.enableAQ) {
            ShimLog("📊 NVENC spatial AQ strength: %d (0 = driver auto)\n", aqStrength);
        }

        g_reconActive = false;
        if (g_benchRecon) {
            if (g_nvEncoder->GetCapabilityValue(codecGuid, NV_ENC_CAPS_OUTPUT_RECON_SURFACE)) {
                initializeParams.enableReconFrameOutput = 1;
            } else {
                ShimLog("⚠️  bench: this GPU/codec offers no reconstructed-frame output\n");
            }
        }

        g_nvEncoder->CreateEncoder(&initializeParams);

        if (initializeParams.enableReconFrameOutput) {
            D3D11_TEXTURE2D_DESC rd = {};
            rd.Width = (UINT)width; rd.Height = (UINT)height;
            rd.MipLevels = 1; rd.ArraySize = 1;
            rd.Format = is_hdr ? DXGI_FORMAT_P010 : DXGI_FORMAT_NV12;
            rd.SampleDesc.Count = 1;
            rd.Usage = D3D11_USAGE_DEFAULT;
            rd.BindFlags = D3D11_BIND_RENDER_TARGET;
            if (SUCCEEDED(g_device->CreateTexture2D(&rd, nullptr, &g_reconTex))) {
                try {
                    g_nvEncoder->SetReconOutput(g_reconTex, bufFmt);
                    g_reconActive = true;
                } catch (const NVENCException& e) {
                    ShimLog("⚠️  bench: registering the recon texture failed: %s\n", e.what());
                }
            }
        }

        // Guarantee the FIRST frame out of a freshly-(re)created encoder is a
        // forced IDR with inline headers (FORCEIDR | OUTPUT_SPSPPS). H264/HEVC
        // emit SPS on their natural first keyframe, but NVENC AV1's first frame
        // does NOT carry the sequence header (only OUTPUT_SPSPPS forces it), so
        // without this the first AV1 frame is a header-less non-IDR: the client
        // can't decode it, and a P-like first frame poisons the AV1 decoder for
        // the real IDR that follows. Setting it here fixes AV1 and is a harmless
        // explicit guarantee for H264/HEVC.
        g_force_idr.store(true);

        if (is_hdr) BuildHdrMetadata();

        // Nova RFI foundation: drive NVENC's inputTimeStamp from the caller
        // (Rust passes the client-facing wire frame index per frame), and probe
        // whether this GPU/codec supports reference-picture invalidation. The
        // probe result gates whether Rust advertises RFI to the client at all —
        // a false probe means the whole feature stays off and loss recovery
        // keeps using on-demand IDRs.
        g_nvEncoder->SetUseExternalTimeStamp(true);
        g_lastEncodedFrameIndex = 0;
        g_lastIdrFrameIndex = 0;
        {
            std::lock_guard<std::mutex> lk(g_repairMutex);
            g_repairPending = false;            // a new encoder owes no repairs
        }
        g_rfiSupported =g_nvEncoder->GetCapabilityValue(
                             codecGuid, NV_ENC_CAPS_SUPPORT_REF_PIC_INVALIDATION) != 0;
        ShimLog("🧩 RFI (reference-frame invalidation) support for %s: %s (DPB holds %u ref frames at %dx%d, %s)\n",
               codec, g_rfiSupported ? "YES" : "no", g_refFramesInDpb, width, height,
               g_refFramesInDpb >= 12 ? "deep enough to repair a typical loss"
                                      : "shallow, most invalidations fall back to IDR");

        // Intra refresh is Nova's repair path on every codec, so whether this
        // GPU actually honours it for this codec is worth stating rather than
        // assuming. The capability is reported per codec GUID.
        const bool irSupported = g_nvEncoder->GetCapabilityValue(
                                     codecGuid, NV_ENC_CAPS_SUPPORT_INTRA_REFRESH) != 0;
        const bool shallowDpb = g_refFramesInDpb <= kShallowDpbForIntraRefresh;
        ShimLog("[IR] Intra refresh for %s: cap=%s, requested=%s (period=%u, sweep=%u frames) "
                "- DPB %u is the %s tier, so the rolling sweep is %s\n",
               codec, irSupported ? "YES" : "no",
               g_intraRefreshActive ? "ON" : "OFF",
               kIntraRefreshPeriod, kIntraRefreshCnt,
               g_refFramesInDpb,
               shallowDpb ? "shallow" : "deep",
               g_intraRefreshActive ? "the repair path of last resort"
               : shallowDpb ? "off for this GameStream client (it requests an IDR on every loss)"
                            : "not needed (RFI repairs with a P-frame)");
        if (g_intraRefreshActive && !irSupported) {
            ShimLog("[IR] WARNING: intra refresh requested but UNSUPPORTED for %s on this GPU "
                    "- this codec has no repair path for lost packets.\n", codec);
        }

        if (codecGuid == NV_ENC_CODEC_AV1_GUID) {
            // Tile geometry was never logged, so the partitioning Nova actually
            // ships was simply unknown. It matters when reading a corruption
            // report: a damaged band that aligns to a tile-row boundary is a
            // different fault from one that does not. 0 means "the smallest
            // number of tiles the standard allows", resolved by the driver; a
            // non-zero value is rounded DOWN to a power of two. These are the
            // values submitted at CreateEncoder, so a 0 here is a question the
            // driver answered internally, not a committed geometry.
            const NV_ENC_CONFIG_AV1& av1cfg = g_encConfig.encodeCodecConfig.av1Config;
            ShimLog("[AV1] tiles: numTileColumns=%u numTileRows=%u customTileConfig=%u "
                    "(0 = driver picks the standard minimum) at %dx%d\n",
                   av1cfg.numTileColumns, av1cfg.numTileRows,
                   (unsigned)av1cfg.enableCustomTileConfig, width, height);
        }

        ShimLog("✅ NVENC READY (%s%s @ %dx%d, %d Kbps, %d fps)\n",
               codec, is_hdr ? "/HDR10/Main10" : "", width, height, bitrate_kbps, fps);
        // Single-line codec summary so the operator can instantly confirm
        // which pipeline is running without parsing the full init log.
        const char* codec_label =
            (g_encoderCodec == 1 && is_hdr) ? "HEVC (H.265) - 10-bit HDR"  :
            (g_encoderCodec == 1)            ? "HEVC (H.265) - 8-bit SDR"   :
            (g_encoderCodec == 2)            ? "AV1"                         :
                                               "H.264 - 8-bit SDR";
        ShimLog("[NVENC] Initialized Codec: %s\n", codec_label);
        return 0;
    }
    catch (const NVENCException& e) {
        g_lastInitStatus = static_cast<int>(e.getErrorCode());
        ShimLog("❌ InitEncoder failed (NVENCSTATUS %d): %s\n", g_lastInitStatus, e.what());
        return -1;
    }
    catch (const std::exception& e) {
        ShimLog("❌ InitEncoder failed: %s\n", e.what());
        return -1;
    }
}

// ── Retire what an LTR recovery must not be followed by ─────────────────────
//
// `ltrUseFrameBitmap` constrains the ONE frame it is set on. It does not touch
// the short-term references in the DPB, so the frame after the recovery is free
// to predict from them again -- and they are exactly the pictures the client
// never decoded: the lost ones, and the ones after the loss that Echo's
// keyframe gate withheld from its decoder. A decoder handed a slice that names
// a reference it does not hold does not error. FFmpeg's HEVC decoder
// substitutes a mid-grey picture and carries on; MediaCodec smears. Either way
// the client sees nothing it can call a loss, so it never asks again, and the
// damage outlives every intra sweep because each new LTR mark snapshots it.
//
// Live 2026-10-05, the first time Tier 1 ever fired on the Xbox: RFI declined
// 170-182 at DPB 5, the LTR path repaired frame 183 against frame 137, and the
// picture filled with grey blocks that never cleared while the client sent no
// further repair request for the rest of the session. The Pixel took the same
// path seven times that day at 1080p, where intra refresh is off and nothing
// rewrites a damaged region at all.
//
// So before the recovery frame is encoded, retire every reference newer than
// the long-term picture it recovers against:
//
//   * the other LTR slot, when it is newer -- ArmLtrRecovery picked the newest
//     CONFIRMED slot (or, with no acks, the oldest), so a newer one is
//     unconfirmed by construction; its slot is cleared so no later recovery
//     can point at a picture NVENC has dropped;
//   * every short-term frame that can still be in the DPB.
//
// Retiring a frame the client does hold costs nothing: the recovery frame
// predicts from the LTR alone, and its successors from the recovery frame.
//
// Runs on the encode thread, immediately before the recovery encode, so the
// newest encoded frame is known exactly -- a frame in flight on another thread
// cannot slip past. Returns false if NVENC refused, and the caller then sends
// an IDR instead: the behaviour that existed before LTR, never worse.
static bool RetireReferencesNewerThanLtr(uint32_t useBitmap) {
    uint64_t ltrFrame = 0;
    for (uint32_t i = 0; i < kLtrNumFrames; ++i) {
        if ((useBitmap & (1u << i)) && g_ltrSlotFrame[i] > ltrFrame) ltrFrame = g_ltrSlotFrame[i];
    }
    if (ltrFrame == 0) {
        ShimLog("[LTR] recovery slot was emptied after arming — sending an IDR instead\n");
        return false;
    }

    for (uint32_t i = 0; i < kLtrNumFrames; ++i) {
        if ((useBitmap & (1u << i)) || g_ltrSlotFrame[i] <= ltrFrame) continue;
        if (!g_nvEncoder->InvalidateRefFrame(g_ltrSlotFrame[i])) {
            ShimLog("[LTR] could not retire newer LTR frame %llu — sending an IDR instead\n",
                   (unsigned long long)g_ltrSlotFrame[i]);
            return false;
        }
        g_ltrSlotFrame[i] = 0;
    }

    const uint64_t lastEnc = g_lastEncodedFrameIndex.load();
    if (lastEnc <= ltrFrame) return true;   // nothing newer was ever encoded

    // The DPB window: nothing older than this can still be a reference.
    uint64_t lo = lastEnc + 1 > g_refFramesInDpb ? lastEnc + 1 - g_refFramesInDpb : 1;
    if (lo <= ltrFrame) lo = ltrFrame + 1;

    // Frames in the window that have already slid out of the DPB may be
    // refused, and that is harmless. The NEWEST encoded frame is a reference by
    // construction, so its retirement is the proof that this worked at all.
    uint32_t retired = 0;
    bool newestRetired = false;
    for (uint64_t f = lo; f <= lastEnc; ++f) {
        if (g_nvEncoder->InvalidateRefFrame(f)) {
            ++retired;
            if (f == lastEnc) newestRetired = true;
        }
    }
    if (!newestRetired) {
        ShimLog("[LTR] could not retire frame %llu ahead of the recovery — sending an IDR instead\n",
               (unsigned long long)lastEnc);
        return false;
    }
    ShimLog("[LTR] retired %u newer reference(s) in %llu-%llu before recovering against frame %llu\n",
           retired, (unsigned long long)lo, (unsigned long long)lastEnc,
           (unsigned long long)ltrFrame);
    return true;
}

static int InvalidateRefFramesOnEncodeThread(uint64_t first_frame, uint64_t last_frame);
static int ArmLtrRecovery();

// Walk the repair ladder for whatever the client reported since the last frame.
// ENCODE THREAD ONLY, before the frame's picture parameters are built. Returns
// true when the repair needs THIS frame to be an IDR.
//
//   * already an IDR    -- the IDR repairs everything; nothing else to do.
//   * stale             -- the range ends before the most recent IDR, which has
//                          already replaced every picture in it. Dropped.
//   * straddles an IDR  -- nothing before the IDR is in the DPB any more, so
//                          the range is clipped to start at it.
//   * RFI, then LTR, then IDR, exactly as the callers used to do it.
static bool DrainRepairQueue(bool alreadyIdr) {
    uint64_t first, last;
    bool charged;
    {
        std::lock_guard<std::mutex> lk(g_repairMutex);
        if (!g_repairPending) return false;
        g_repairPending = false;
        first   = g_repairFirst;
        last    = g_repairLast;
        charged = g_repairCharged;
    }
    if (alreadyIdr) {
        ShimLog("🧩 repair %llu-%llu: this frame is already an IDR — nothing more to do\n",
               (unsigned long long)first, (unsigned long long)last);
        return false;
    }
    const uint64_t lastIdr = g_lastIdrFrameIndex.load();
    if (lastIdr != 0 && last < lastIdr) {
        ShimLog("🧩 repair %llu-%llu ignored — the IDR at frame %llu already replaced those pictures\n",
               (unsigned long long)first, (unsigned long long)last, (unsigned long long)lastIdr);
        return false;
    }
    if (first < lastIdr) first = lastIdr;

    if (InvalidateRefFramesOnEncodeThread(first, last)) return false;
    if (ArmLtrRecovery())                               return false;
    if (charged) g_repairIdrFallbacks.fetch_add(1);
    return true;
}

// ==================== ENCODE FRAME ====================
extern "C" __declspec(dllexport) int EncodeFrame(
    void* /*encoder*/, void* d3d11_texture,
    int /*width*/, int /*height*/,
    uint8_t* out_buffer, int max_size,
    uint64_t frame_index)
{
    if (!g_nvEncoder || !d3d11_texture) return -1;

    ID3D11Texture2D* dxgiFrame = (ID3D11Texture2D*)d3d11_texture;

    // Use dimensions cached in InitColorConversion — avoids a per-frame COM
    // GetDesc() round-trip on the hot encode path. Resolution can only change
    // on a rebind (which calls InitColorConversion again), so the cache is
    // always current for the session.
    const UINT        fw         = g_encWidth;
    const UINT        fh         = g_encHeight;

    // Re-read the SOURCE geometry every frame. GetDesc reads the texture's own
    // cached descriptor (no driver round-trip), and keying this off the pointer
    // instead was an ABA hazard: a backend swap frees one capture texture and
    // allocates another, which D3D can hand back at the SAME address — the
    // stale size/format would then survive a real change, CopyResource would
    // silently no-op on the mismatch, and the wrong conversion shader would run
    // on whatever the composite still held. Exactly the class of bug this whole
    // batch has been chasing; not worth re-introducing to save a struct copy.
    {
        D3D11_TEXTURE2D_DESC srcDesc = {};
        dxgiFrame->GetDesc(&srcDesc);
        const bool changed = (srcDesc.Width != g_capWidth) || (srcDesc.Height != g_capHeight)
                          || (srcDesc.Format != g_capFmt);
        g_capWidth  = srcDesc.Width;
        g_capHeight = srcDesc.Height;
        g_capFmt    = srcDesc.Format;
        g_lastSrcTex = dxgiFrame;
        if (changed) {
            UpdateScaleRect();
            ShimLog("🔭 Capture %ux%u fmt=0x%X → encoder %ux%u fmt=0x%X: dst rect %ux%u at (%u,%u)%s\n",
                    g_capWidth, g_capHeight, (unsigned)g_capFmt, fw, fh,
                    (unsigned)(g_isHdr ? DXGI_FORMAT_P010 : DXGI_FORMAT_NV12),
                    g_dstW, g_dstH, g_dstX, g_dstY,
                    g_letterboxed ? " (letterboxed)" : "");
        }
    }

    // The composite matches the SOURCE, never the encoder — CopyResource below
    // requires an exact size+format match and silently no-ops otherwise (that
    // no-op, leaving an uninitialised texture, is the historical "green frame").
    // Scaling to the encoder's size happens in the conversion draw.
    const DXGI_FORMAT captureFmt = g_capFmt;
    if (!EnsureSizedTexture(&g_compositeTex, &g_compositeRTV, (int)g_capWidth, (int)g_capHeight, D3D11_BIND_RENDER_TARGET | D3D11_BIND_SHADER_RESOURCE, captureFmt)) {
        return 0;
    }

    // Rebuild the cached SRV when g_compositeTex was (re)created (resize or format switch).
    if (g_compositeSrvTex != g_compositeTex) {
        if (g_compositeSRV) { g_compositeSRV->Release(); g_compositeSRV = nullptr; }
        if (FAILED(g_device->CreateShaderResourceView(g_compositeTex, nullptr, &g_compositeSRV))) {
            ShimLog("❌ Failed to create cached SRV on composite tex\n");
            return 0;
        }
        g_compositeSrvTex = g_compositeTex;
    }

    // Refresh the composite from the source on EVERY call — including a
    // static-desktop replay of the same dxgiFrame — so the cursor overlay
    // drawn below never persists into the next iteration's source (no
    // "stamped" cursor trails).
    //
    // ONE queued copy, NO CPU fence — deliberate (see the g_compositeTex
    // declaration comment): dxgiFrame is Nova's own stable cache texture, only
    // ever written by this same thread on this same immediate context, so
    // same-context command ordering already guarantees (a) this copy reads the
    // finished capture data and (b) the NEXT capture copy into dxgiFrame runs
    // after this frame's reads. The NVENC driver likewise orders the encode
    // after the conversion draws on the mapped input texture. The old
    // event-query busy-spin here stalled the capture thread for a full GPU
    // queue drain every frame — with FP16/HDR frames (2× the bytes of BGRA8)
    // it was a per-frame stall that scaled with exactly the workload that
    // showed pan micro-stutter.
    g_context->CopyResource(g_compositeTex, dxgiFrame);

    // Composite the cursor onto g_compositeTex before NV12 conversion
    // (Sunshine's approach: blend into an intermediate render-targetable
    // surface, since the DXGI duplication texture may not support that bind).
    // No cursor-motion IDR forcing: with CBR + infinite GOP (see InitEncoder)
    // the rate controller scrubs any P-frame residue within a few frames on
    // its own — forcing IDRs only degrades quality (Sunshine never does it).
    if (g_cursorVisible && (g_cursorSRV || g_cursorXorSRV) && g_cursorTexW > 0 && g_cursorTexH > 0) {
        DrawCursorOverlay();
    }

    // Bug-reporter frame capture. Costs one relaxed atomic load unless somebody
    // has armed it — see snapshot.cpp on why nothing here runs continuously.
    //
    // Placed AFTER the cursor overlay and BEFORE the colour conversion on
    // purpose: this is the last point at which the frame is still the picture a
    // human would recognise. One step later it is NV12/P010 in the encoder's
    // colour space, which is the right thing to encode and the wrong thing to
    // attach to a bug report.
    NovaSnapshotOnFrame(g_device, g_context, g_compositeTex);

    // HDR: CS writes BT.2020 NCL PQ YCbCr directly to P010 plane UAVs (D3D11.3
    // per-plane typed views on a single DXGI_FORMAT_P010 intermediate texture).
    // CopyResource (P010→P010, same format) then feeds NVENC — no VP involved.
    if (g_isHdr && g_hdrYPS) {
        // HDR path: FP16 scRGB composite → P010 via typed-RTV pixel shaders (Apollo approach).
        // Replaces the CS+UAV path whose R16_UNORM typed-UAV-store support is optional
        // and silently produces zeros (green screen) when unsupported by the driver.
        if (!g_p010YRtv || !g_p010UVRtv) {
            ShimLog("⚠️  HDR P010 RTVs not ready — frame dropped\n");
            return 0;
        }

        if (!g_compositeSRV) {
            ShimLog("❌ HDR: composite SRV not ready\n");
            return 0;
        }
        ID3D11ShaderResourceView* srcSRV = g_compositeSRV;

        // Pick the conversion for the CAPTURE's colour space. An HDR session
        // whose capture is plain SDR BGRA8 (the logon screen — a
        // SYSTEM-fallback Worker can't put the VDD into FP16) goes through the
        // sRGB→BT.2020-PQ path instead, so the session's format never has to
        // change underneath the client's decoder.
        const bool srcIsFp16 = (g_capFmt == DXGI_FORMAT_R16G16B16A16_FLOAT);
        ID3D11PixelShader* yPS  = srcIsFp16 ? g_hdrYPS  : g_sdr2hdrYPS;
        ID3D11PixelShader* uvPS = srcIsFp16 ? g_hdrUVPS : g_sdr2hdrUVPS;
        if (!yPS || !uvPS) {
            ShimLog("⚠️  HDR: no conversion shader for capture fmt 0x%X — frame dropped\n",
                    (unsigned)g_capFmt);
            return 0;
        }

        // Unbind any lingering RTV (cursor overlay).
        ID3D11RenderTargetView* nullRTV = nullptr;
        g_context->OMSetRenderTargets(1, &nullRTV, nullptr);

        // Aspect-ratio bars, when the capture's shape differs from the
        // session's. Full-range PQ black is Y=0, neutral chroma is 0.5.
        if (g_letterboxed) {
            const float blackY[4]  = { 0.0f, 0.0f, 0.0f, 0.0f };
            const float neutral[4] = { 0.5f, 0.5f, 0.0f, 0.0f };
            g_context->ClearRenderTargetView(g_p010YRtv,  blackY);
            g_context->ClearRenderTargetView(g_p010UVRtv, neutral);
        }

        g_context->IASetPrimitiveTopology(D3D11_PRIMITIVE_TOPOLOGY_TRIANGLELIST);
        g_context->IASetInputLayout(nullptr);
        g_context->VSSetShader(g_yuvVS, nullptr, 0);
        g_context->PSSetShaderResources(0, 1, &srcSRV);
        g_context->PSSetSamplers(0, 1, &g_cursorSampler); // linear, clamp
        // SDR white level (b0) — uploaded only when Rust reported a change.
        if (g_toneMapCB) {
            if (g_sdrWhiteDirty.exchange(false)) {
                ToneMapParams p = { g_sdrWhiteScRGB.load(), { 0.0f, 0.0f, 0.0f } };
                g_context->UpdateSubresource(g_toneMapCB, 0, nullptr, &p, 0, 0);
            }
            g_context->PSSetConstantBuffers(0, 1, &g_toneMapCB);
        }

        // The viewport IS the scaler: the fullscreen triangle's [0,1] UV span
        // is rasterised across exactly this rect, so a linear-sampled capture
        // of any size lands scaled into the session-sized surface.
        const float dx = (float)g_dstX, dy = (float)g_dstY;
        const float dw = (float)g_dstW, dh = (float)g_dstH;

        // Y plane pass — full resolution.
        D3D11_VIEWPORT vp = { dx, dy, dw, dh, 0.0f, 1.0f };
        g_context->RSSetViewports(1, &vp);
        g_context->OMSetRenderTargets(1, &g_p010YRtv, nullptr);
        g_context->PSSetShader(yPS, nullptr, 0);
        g_context->Draw(3, 0);

        // UV plane pass — half resolution (4:2:0). The rect is even-aligned, so
        // halving it stays on exact chroma sample boundaries.
        vp.TopLeftX = dx * 0.5f; vp.TopLeftY = dy * 0.5f;
        vp.Width    = dw * 0.5f; vp.Height   = dh * 0.5f;
        g_context->RSSetViewports(1, &vp);
        g_context->OMSetRenderTargets(1, &g_p010UVRtv, nullptr);
        g_context->PSSetShader(uvPS, nullptr, 0);
        g_context->Draw(3, 0);

        // Unbind before encode — RTV/SRV hazard.
        g_context->OMSetRenderTargets(1, &nullRTV, nullptr);
        ID3D11ShaderResourceView* nullSRV = nullptr;
        g_context->PSSetShaderResources(0, 1, &nullSRV);
        g_context->VSSetShader(nullptr, nullptr, 0);
        g_context->PSSetShader(nullptr, nullptr, 0);
        // srcSRV is the cached g_compositeSRV — do NOT Release here.

        // No CopyResource — we drew directly into the NVENC P010 input texture.
    } else {
        // SDR path: BGRA8 composite → NV12 via typed-RTV shader draws (Apollo approach).
        // Two passes: Y plane (full resolution) then UV plane (half resolution).
        // Replacing VideoProcessorBlt which silently misproduces NV12 on some drivers.
        if (!g_yuvVS || !g_sdrYPS || !g_sdrUVPS || !g_nv12YRtv || !g_nv12UVRtv) {
            ShimLog("⚠️  SDR shader/RTV not ready — frame dropped\n");
            return 0;
        }

        if (!g_compositeSRV) {
            ShimLog("⚠️  SDR: composite SRV not ready — frame dropped\n");
            return 0;
        }
        ID3D11ShaderResourceView* srcSRV = g_compositeSRV;

        // Mirror of the HDR path: convert from whatever the capture actually
        // is. FP16 here means an SDR session reading an HDR (Advanced Color)
        // surface — rescale from HDR reference white and re-encode as sRGB.
        const bool srcIsFp16 = (g_capFmt == DXGI_FORMAT_R16G16B16A16_FLOAT);
        ID3D11PixelShader* yPS  = srcIsFp16 ? g_hdr2sdrYPS  : g_sdrYPS;
        ID3D11PixelShader* uvPS = srcIsFp16 ? g_hdr2sdrUVPS : g_sdrUVPS;
        if (!yPS || !uvPS) {
            ShimLog("⚠️  SDR: no conversion shader for capture fmt 0x%X — frame dropped\n",
                    (unsigned)g_capFmt);
            return 0;
        }

        // Unbind any lingering RTV (cursor overlay) before setting new ones.
        ID3D11RenderTargetView* nullRTV = nullptr;
        g_context->OMSetRenderTargets(1, &nullRTV, nullptr);

        // Aspect-ratio bars. BT.709 LIMITED range here, so black is Y=16/255
        // and neutral chroma is 128/255 — clearing to 0 would give the
        // "blacker than black" crush the limited-range decoder clips oddly.
        if (g_letterboxed) {
            const float blackY[4]  = { 16.0f/255.0f, 0.0f, 0.0f, 0.0f };
            const float neutral[4] = { 128.0f/255.0f, 128.0f/255.0f, 0.0f, 0.0f };
            g_context->ClearRenderTargetView(g_nv12YRtv,  blackY);
            g_context->ClearRenderTargetView(g_nv12UVRtv, neutral);
        }

        g_context->IASetPrimitiveTopology(D3D11_PRIMITIVE_TOPOLOGY_TRIANGLELIST);
        g_context->IASetInputLayout(nullptr);
        g_context->VSSetShader(g_yuvVS, nullptr, 0);
        g_context->PSSetShaderResources(0, 1, &srcSRV);
        g_context->PSSetSamplers(0, 1, &g_cursorSampler); // linear, clamp
        // SDR white level (b0) — uploaded only when Rust reported a change.
        if (g_toneMapCB) {
            if (g_sdrWhiteDirty.exchange(false)) {
                ToneMapParams p = { g_sdrWhiteScRGB.load(), { 0.0f, 0.0f, 0.0f } };
                g_context->UpdateSubresource(g_toneMapCB, 0, nullptr, &p, 0, 0);
            }
            g_context->PSSetConstantBuffers(0, 1, &g_toneMapCB);
        }

        // The viewport IS the scaler — see the HDR path's note.
        const float dx = (float)g_dstX, dy = (float)g_dstY;
        const float dw = (float)g_dstW, dh = (float)g_dstH;

        // Y plane pass — full resolution.
        D3D11_VIEWPORT vp = { dx, dy, dw, dh, 0.0f, 1.0f };
        g_context->RSSetViewports(1, &vp);
        g_context->OMSetRenderTargets(1, &g_nv12YRtv, nullptr);
        g_context->PSSetShader(yPS, nullptr, 0);
        g_context->Draw(3, 0);

        // UV plane pass — half resolution (4:2:0 chroma subsampling).
        vp.TopLeftX = dx * 0.5f; vp.TopLeftY = dy * 0.5f;
        vp.Width    = dw * 0.5f; vp.Height   = dh * 0.5f;
        g_context->RSSetViewports(1, &vp);
        g_context->OMSetRenderTargets(1, &g_nv12UVRtv, nullptr);
        g_context->PSSetShader(uvPS, nullptr, 0);
        g_context->Draw(3, 0);

        // Unbind to avoid RTV/SRV hazards on subsequent calls.
        g_context->OMSetRenderTargets(1, &nullRTV, nullptr);
        ID3D11ShaderResourceView* nullSRV = nullptr;
        g_context->PSSetShaderResources(0, 1, &nullSRV);
        g_context->VSSetShader(nullptr, nullptr, 0);
        g_context->PSSetShader(nullptr, nullptr, 0);
        // srcSRV is the cached g_compositeSRV — do NOT Release here.
    }

    std::vector<NvEncOutputFrame> vPacket;
    // Nova RFI: every frame carries picParams now, because inputTimeStamp must
    // equal the client-facing wire frame index on EVERY frame (not just IDRs)
    // for reference invalidation to target frames by that index. The SDK
    // wrapper honours this only because SetUseExternalTimeStamp(true) was set at
    // init; otherwise it would overwrite inputTimeStamp with its own counter.
    NV_ENC_PIC_PARAMS picParams = {};
    picParams.inputTimeStamp = frame_index;
    // Held in a local because the recorder wants it too. `exchange` consumes the
    // flag, so a second read further down would always answer false — and a
    // recording whose Clusters never start on a keyframe is a recording no
    // player can seek in.
    bool forceIdr = g_force_idr.exchange(false);
    // Client-reported loss is repaired here and nowhere else -- see
    // g_repairMutex. Must precede the LTR consumption below: the ladder's
    // second rung arms g_ltrUsePending for this very frame.
    if (DrainRepairQueue(forceIdr)) forceIdr = true;
    // An armed LTR recovery is consumed HERE, before the IDR flags are built,
    // because retiring the references it depends on can fail -- and a failed
    // retirement must turn this very frame into an IDR rather than emit a
    // recovery frame whose successors predict from pictures the client lacks.
    uint32_t ltrUseBitmap = 0;
    if (g_ltrActive && !forceIdr) {
        ltrUseBitmap = g_ltrUsePending.exchange(0);
        if (ltrUseBitmap && !RetireReferencesNewerThanLtr(ltrUseBitmap)) {
            ltrUseBitmap = 0;
            forceIdr     = true;
        }
    }
    if (forceIdr) {
        // NV_ENC_PIC_FLAG_FORCEIDR alone generates the IDR slice but does NOT
        // guarantee inline SPS/PPS/VPS headers unless the codec config set
        // repeatSPSPPS=1 for a *periodic* IDR. For on-demand IDRs triggered by
        // RequestIdrFrame(), NV_ENC_PIC_FLAG_OUTPUT_SPSPPS must be combined so
        // the decoder receives the parameter-set NALUs in the same packet and
        // can initialize immediately — without it the client sees an IDR with no
        // SPS and refuses to render, producing the 10-second watchdog timeout.
        picParams.encodePicFlags = NV_ENC_PIC_FLAG_FORCEIDR | NV_ENC_PIC_FLAG_OUTPUT_SPSPPS;
        if (g_isHdr && g_hdrMetadataReady && g_encoderCodec == 1) {
            // Manual byte-packed SEI injection matching FFmpeg/Apollo/Sunshine:
            // MDCV (type 137, 24 bytes big-endian) + MaxCLL (type 144, 4 bytes).
            // seiPayloadArray bypasses NVENC's broken native pMasteringDisplay path
            // and writes the SEI NAL unit bytes directly into the bitstream.
            picParams.codecPicParams.hevcPicParams.seiPayloadArrayCnt = 2;
            picParams.codecPicParams.hevcPicParams.seiPayloadArray    = g_hdrSeiPayloads;
        }
    }

    // ── Long-term reference bookkeeping ──────────────────────────────────────
    //
    // Three mutually exclusive things can happen to a frame, in this order of
    // precedence:
    //
    //   IDR      -- an IDR empties the DPB, so every LTR slot it held is gone.
    //               Clearing them here is what stops a later recovery pointing
    //               at a picture the decoder has already discarded.
    //   recover  -- an LTR bitmap was armed by ArmLtrRecovery(); this frame
    //               references it instead of the frame before it. It does not
    //               also mark, so a repair never becomes the thing future
    //               repairs depend on.
    //   mark     -- the periodic case: hand this frame to a slot and move on.
    //
    // All of this runs on the encode thread, which is the only writer of the
    // slot table; the atomics are the ones Rust can touch from elsewhere.
    bool ltrRecoveryFrame = false;
    if (g_ltrActive) {
        if (forceIdr) {
            for (uint32_t i = 0; i < kLtrNumFrames; ++i) g_ltrSlotFrame[i] = 0;
            g_ltrUsePending.store(0);
            g_ltrNextMarkIdx   = 0;
            g_ltrMarkCountdown = g_ltrMarkInterval;
        } else if (const uint32_t useBitmap = ltrUseBitmap) {
            ltrRecoveryFrame = true;
            if (g_encoderCodec == 1) {
                picParams.codecPicParams.hevcPicParams.ltrUseFrames     = 1;
                picParams.codecPicParams.hevcPicParams.ltrUseFrameBitmap = useBitmap;
            } else {
                picParams.codecPicParams.h264PicParams.ltrUseFrames     = 1;
                picParams.codecPicParams.h264PicParams.ltrUseFrameBitmap = useBitmap;
            }
            ShimLog("[LTR] frame %llu encoded against LTR bitmap 0x%x — repaired without a keyframe\n",
                   (unsigned long long)frame_index, useBitmap);
        } else if (g_ltrMarkCountdown > 0 && --g_ltrMarkCountdown == 0) {
            const uint32_t idx = g_ltrNextMarkIdx;
            if (g_encoderCodec == 1) {
                picParams.codecPicParams.hevcPicParams.ltrMarkFrame    = 1;
                picParams.codecPicParams.hevcPicParams.ltrMarkFrameIdx = idx;
            } else {
                picParams.codecPicParams.h264PicParams.ltrMarkFrame    = 1;
                picParams.codecPicParams.h264PicParams.ltrMarkFrameIdx = idx;
            }
            g_ltrSlotFrame[idx] = frame_index;
            g_ltrNextMarkIdx    = (idx + 1) % kLtrNumFrames;
            g_ltrMarkCountdown  = g_ltrMarkInterval;
        }
    }
    if (g_reconActive) picParams.encodePicFlags |= NV_ENC_PIC_FLAG_OUTPUT_RECON_FRAME;
    g_nvEncoder->EncodeFrame(vPacket, &picParams);
    if (!vPacket.empty()) g_lastFrameAvgQp.store(vPacket[0].frameAvgQP);
    g_lastEncodedFrameIndex.store(frame_index);
    if (forceIdr) g_lastIdrFrameIndex.store(frame_index);
    // Tie the RFI recovery marker to the frame just encoded: if an invalidation
    // landed since the last encode, THIS frame is the one that references the
    // re-pointed (older, good) frame, so the wire must mark it type 5.
    g_lastFrameRecovery.store(g_rfiConfirm.exchange(false));
    g_lastFrameLtrRecovery.store(ltrRecoveryFrame);

    int  total_size  = 0;
    int  wanted_size = 0;
    bool truncated   = false;
    for (const auto& packet : vPacket) {
        int chunk = (int)packet.frame.size();
        wanted_size += chunk;
        if (total_size + chunk > max_size) { truncated = true; continue; }
        memcpy(out_buffer + total_size, packet.frame.data(), chunk);
        total_size += chunk;
    }
    // Local recording tees off HERE, from the same bytes that are about to be
    // handed to the caller — so what lands in the file is byte-identical to what
    // goes on the wire, and no second encode exists to disagree with it.
    //
    // After the truncation check below would be wrong (a truncated frame is not
    // worth recording), and before the copy above would mean re-walking
    // `vPacket`. This is the one point where the frame is complete, contiguous,
    // and still Annex-B.
    //
    // `RecorderSubmit` is a memcpy into a bounded queue and a notify; it never
    // touches a disk on this thread. See recorder.cpp.
    if (!truncated && total_size > 0 && RecorderIsActive()) {
        RecorderSubmit(out_buffer, total_size, forceIdr ? 1 : 0, frame_index);
    }

    if (truncated) {
        // What leaves here is a STRUCTURALLY INCOMPLETE temporal unit: the
        // client cannot decode it, and every frame that references it inherits
        // the damage. This used to be a bare `break` — no error, no log, and
        // indistinguishable downstream from a healthy small frame.
        //
        // Behaviour is deliberately unchanged (still a partial frame, not an
        // error return): the point of this pass is to make the condition
        // FALSIFIABLE. If it ever fires, the correct fix is to drop the frame
        // and force an IDR, which is a real behaviour change and wants its own
        // decision. Throttled because this is the per-frame hot path — loud on
        // the first occurrence, then about once a second at 120 fps.
        static std::atomic<uint64_t> s_truncCount{0};
        const uint64_t n = s_truncCount.fetch_add(1) + 1;
        if (n == 1 || (n % 120) == 0) {
            ShimLog("[X] EncodeFrame TRUNCATED frame %llu: encoder produced %d bytes across %zu "
                    "packet(s), caller buffer holds %d, sent %d (occurrence #%llu). "
                    "The client CANNOT decode this frame.\n",
                    (unsigned long long)frame_index, wanted_size, vPacket.size(),
                    max_size, total_size, (unsigned long long)n);
        }
    }

    return total_size;
}

// ==================== RECONFIGURE BITRATE ====================
// Retargets CBR rate control to the bitrate the client actually negotiated
// in its RTSP ANNOUNCE (x-nv-vqos[0].bw.maximumBitrateKbps). The encoder is
// created at process startup with the CLI default — with CBR the encoder
// holds that rate constantly, so streaming above what the client asked for
// saturates the link and Moonlight aborts with bitrate warnings.
extern "C" __declspec(dllexport) int ReconfigureBitrate(int bitrate_kbps, int fps) {
    if (!g_nvEncoder || bitrate_kbps <= 0) return -1;
    if (fps <= 0) fps = g_encoderFps;

    uint32_t newRate = (uint32_t)bitrate_kbps * 1000;
    bool rateChanged = (newRate != g_encConfig.rcParams.averageBitRate);
    bool fpsChanged  = ((uint32_t)fps != g_initParams.frameRateNum);
    if (!rateChanged && !fpsChanged) return 0;

    g_encConfig.rcParams.averageBitRate = newRate;
    g_encConfig.rcParams.vbvBufferSize  = newRate / (uint32_t)fps * kVbvFrames;

    if (fpsChanged) {
        g_initParams.frameRateNum = (uint32_t)fps;
        g_initParams.frameRateDen = 1;
        g_encoderFps = fps;
    }

    NV_ENC_RECONFIGURE_PARAMS rp = { NV_ENC_RECONFIGURE_PARAMS_VER };
    rp.reInitEncodeParams              = g_initParams;
    rp.reInitEncodeParams.encodeConfig = &g_encConfig;
    // An IDR here is NOT required to change the rate, and forcing one was
    // expensive in a way that hid behind the QoS loop. `resetEncoder` stays 0,
    // so the reference chain survives a reconfigure untouched: NVENC simply
    // spends a new budget from the next P-frame onward.
    //
    // Measured live 2026-08-22 at 4K120: the ramp fires roughly every few
    // seconds, and 161 ramp events meant 161 forced 4K keyframes -- each one a
    // CBR spike that the frames around it pay for, which is exactly the
    // "bright blocks and blur" the stream was being judged on. The repair
    // IDRs were being blamed for artefacts the rate controller was creating.
    //
    // An fps change is different: the VBV is sized per frame and the cadence
    // the decoder is pacing to has moved, so a clean restart there is worth
    // one keyframe. That path is rare (a codec/geometry renegotiation), unlike
    // the bitrate ramp which runs continuously.
    rp.forceIDR = fpsChanged ? 1 : 0;

    try {
        g_nvEncoder->Reconfigure(&rp);
    } catch (const std::exception& e) {
        ShimLog("❌ ReconfigureBitrate failed: %s\n", e.what());
        return -2;
    }

    ShimLog("📊 NVENC reconfigured: CBR bitrate=%u fps=%u vbvBufferSize=%u (client-negotiated)\n",
           g_encConfig.rcParams.averageBitRate, (uint32_t)fps, g_encConfig.rcParams.vbvBufferSize);
    return 0;
}

// ==================== FORCE IDR ====================
// Sets a flag picked up by the next EncodeFrame() call, which passes
// NV_ENC_PIC_FLAG_FORCEIDR to NVENC. Used to guarantee the first frame sent
// to a newly-connected Moonlight client is a keyframe (with inline SPS/PPS).
extern "C" __declspec(dllexport) void RequestIdrFrame(void* /*encoder*/) {
    g_force_idr.store(true);
}

// Non-zero while a forced IDR or a queued repair is waiting for the next
// EncodeFrame. Both are consumed only when a frame is encoded, and on a still
// screen the capture loop sends a frame only every 200 ms unless it knows one
// is owed -- so it asks here. Read-only; callable from any thread.
extern "C" __declspec(dllexport) int EncodeRequestPending() {
    if (g_force_idr.load()) return 1;
    std::lock_guard<std::mutex> lk(g_repairMutex);
    return g_repairPending ? 1 : 0;
}

// ==================== REFERENCE-FRAME INVALIDATION ====================
// Non-zero return = the client's [first,last] range was invalidated in the
// DPB; the next encoded P-frame references an older good frame, so the client
// recovers WITHOUT a full IDR (no "scanning down" repair sweep). Zero return =
// the range can't be honoured — the caller must try LTR, then force an IDR.
// Mirrors Sunshine nvenc_base::invalidate_ref_frames.
//
// ENCODE THREAD ONLY -- called from DrainRepairQueue. See g_repairMutex for the
// race that running it anywhere else reopens.
static int InvalidateRefFramesOnEncodeThread(uint64_t first_frame, uint64_t last_frame) {
    if (!g_nvEncoder || !g_rfiSupported) return 0;
    if (last_frame < first_frame)        return 0;

    // Everything from the first lost frame up to the most recently encoded one
    // transitively depends on the lost reference, so invalidate the whole tail.
    // Exact here: no other thread can be encoding while this one is.
    uint64_t last_encoded = g_lastEncodedFrameIndex.load();
    if (last_encoded > last_frame) last_frame = last_encoded;

    // If the gap is at least the DPB depth, no un-invalidated reference
    // survives for the next P-frame to key off — an IDR is unavoidable.
    if (last_frame - first_frame + 1 >= (uint64_t)g_refFramesInDpb) {
        ShimLog("🧩 RFI range %llu-%llu >= DPB %u — forcing IDR\n",
               (unsigned long long)first_frame, (unsigned long long)last_frame, g_refFramesInDpb);
        return 0;
    }

    for (uint64_t i = first_frame; i <= last_frame; i++) {
        if (!g_nvEncoder->InvalidateRefFrame(i)) {
            ShimLog("🧩 RFI: InvalidateRefFrame(%llu) failed — forcing IDR\n",
                   (unsigned long long)i);
            return 0;
        }
    }
    ShimLog("🧩 RFI: invalidated %llu-%llu — recovering with a P-frame\n",
           (unsigned long long)first_frame, (unsigned long long)last_frame);
    g_rfiConfirm.store(true); // mark the next encoded frame as the recovery frame
    return 1;
}

// Record a client-reported loss for the encode thread to repair. Callable from
// any thread; never touches NVENC. Two requests that land between frames are
// merged into one range, because repairing only the later one would leave the
// earlier gap in the DPB. `charge` = 0 for a client-side queue overflow; a
// merged range is charged if any part of it was (see g_repairCharged).
extern "C" __declspec(dllexport) void QueueRepair(uint64_t first_frame, uint64_t last_frame,
                                                  int charge) {
    if (last_frame < first_frame) std::swap(first_frame, last_frame);
    std::lock_guard<std::mutex> lk(g_repairMutex);
    if (g_repairPending) {
        if (first_frame < g_repairFirst) g_repairFirst = first_frame;
        if (last_frame  > g_repairLast)  g_repairLast  = last_frame;
        g_repairCharged = g_repairCharged || (charge != 0);
    } else {
        g_repairPending = true;
        g_repairFirst   = first_frame;
        g_repairLast    = last_frame;
        g_repairCharged = (charge != 0);
    }
}

// How many queued repairs had to become an IDR since the last call. Rust turns
// a nonzero answer into its congestion signal.
extern "C" __declspec(dllexport) uint32_t TakeRepairIdrFallbacks() {
    return g_repairIdrFallbacks.exchange(0);
}

// Whether this GPU/codec supports RFI (probed at InitEncoder). Rust reads this
// to decide whether to advertise refPicInvalidation:1 to the client.
// Authorize the deep (16-frame) DPB tier. Call BEFORE InitEncoder, exactly
// like SetHdrMetadata -- InitEncoder reads it once when it sizes the DPB.
//
// This exists because NOTHING IN THE HANDSHAKE REPORTS A DECODER LEVEL.
// Moonlight never sends one: Nova already has to infer H.264 Level 5.2 from
// client behaviour rather than read it (see session_negotiate's fps cap), and
// Echo's SessionRequest carries geometry and codec but no decoder capability
// either. With no way to ask, the only safe assumption is the weakest client
// on the network -- so the deep tier is an explicit operator assertion
// (`[stream] allow_level6_dpb`), not something guessed per session.
//
// Deliberately a parameter rather than a config read inside the shim: when a
// client CAN eventually declare its level (Echo is ours to extend, and
// MediaCodec exposes profileLevels), that per-session answer feeds this same
// input and the tier logic below does not change at all.
extern "C" __declspec(dllexport) void SetDeepDpbAuthorized(int authorized) {
    g_deepDpbAuthorized = (authorized != 0);
}

extern "C" __declspec(dllexport) void SetIntraRefreshAllowed(int allowed) {
    g_intraRefreshAllowed = (allowed != 0);
}

extern "C" __declspec(dllexport) void SetLtrAllowed(int allowed) {
    g_ltrAllowed = (allowed != 0);
}

extern "C" __declspec(dllexport) int RfiSupported() {
    return g_rfiSupported ? 1 : 0;
}

// Whether the most recently encoded frame was an RFI recovery frame (references
// a re-pointed reference after an invalidation). Rust reads this right after
// EncodeFrame to mark that frame's wire type 5.
extern "C" __declspec(dllexport) int LastFrameWasRfiRecovery() {
    return g_lastFrameRecovery.load() ? 1 : 0;
}

// ==================== CLEANUP ====================
// Encoder benchmark: copy the last encoded frame's INPUT (what NVENC was given)
// and its RECONSTRUCTION (what a decoder shows) back to the CPU. P010 only —
// the benchmark scores the HDR10 path. Each buffer holds the Y plane
// (width*height samples) followed by the interleaved UV plane
// (width*height/2 samples), 16-bit, the 10-bit value in the high bits as P010
// stores it. Returns 0, or a negative step code. Stalls the GPU: bench only.
static bool ReadP010(ID3D11Texture2D* src, ID3D11Texture2D** stage, uint16_t* out) {
    D3D11_TEXTURE2D_DESC d = {};
    src->GetDesc(&d);
    if (!*stage) {
        D3D11_TEXTURE2D_DESC s = d;
        s.Usage = D3D11_USAGE_STAGING; s.BindFlags = 0;
        s.CPUAccessFlags = D3D11_CPU_ACCESS_READ; s.MiscFlags = 0;
        if (FAILED(g_device->CreateTexture2D(&s, nullptr, stage))) return false;
    }
    g_context->CopyResource(*stage, src);
    D3D11_MAPPED_SUBRESOURCE m = {};
    if (FAILED(g_context->Map(*stage, 0, D3D11_MAP_READ, 0, &m))) return false;
    // A mapped planar texture is one allocation: the UV plane starts
    // RowPitch * Height bytes in, at the same pitch.
    const uint8_t* base = (const uint8_t*)m.pData;
    const size_t rowBytes = (size_t)d.Width * 2;
    for (UINT y = 0; y < d.Height; ++y)
        memcpy(out + (size_t)y * d.Width, base + (size_t)y * m.RowPitch, rowBytes);
    uint16_t* uv = out + (size_t)d.Width * d.Height;
    const uint8_t* uvBase = base + (size_t)m.RowPitch * d.Height;
    for (UINT y = 0; y < d.Height / 2; ++y)
        memcpy(uv + (size_t)y * d.Width, uvBase + (size_t)y * m.RowPitch, rowBytes);
    g_context->Unmap(*stage, 0);
    return true;
}

extern "C" __declspec(dllexport) int BenchReadPlanes(uint16_t* out_src, uint16_t* out_recon) {
    if (!g_device || !g_context || !g_nvencInputTex) return -1;
    if (!g_reconActive || !g_reconTex) return -2;
    if (!g_isHdr) return -3;
    if (!ReadP010(g_nvencInputTex, &g_benchStageSrc, out_src)) return -4;
    if (!ReadP010(g_reconTex, &g_benchStageRecon, out_recon)) return -5;
    return 0;
}

extern "C" __declspec(dllexport) int CleanupEncoder(void* /*encoder*/) {
    if (g_cursorSRV)         { g_cursorSRV->Release();         g_cursorSRV         = nullptr; }
    if (g_cursorTex)         { g_cursorTex->Release();         g_cursorTex         = nullptr; }
    if (g_cursorXorSRV)      { g_cursorXorSRV->Release();      g_cursorXorSRV      = nullptr; }
    if (g_cursorXorTex)      { g_cursorXorTex->Release();      g_cursorXorTex      = nullptr; }
    if (g_compositeSRV)      { g_compositeSRV->Release();      g_compositeSRV      = nullptr; }
    g_compositeSrvTex = nullptr;
    if (g_compositeRTV)      { g_compositeRTV->Release();      g_compositeRTV      = nullptr; }
    if (g_compositeTex)      { g_compositeTex->Release();      g_compositeTex      = nullptr; }
    if (g_cursorSampler)     { g_cursorSampler->Release();     g_cursorSampler     = nullptr; }
    if (g_cursorBlend)       { g_cursorBlend->Release();       g_cursorBlend       = nullptr; }
    if (g_cursorBlendInvert) { g_cursorBlendInvert->Release(); g_cursorBlendInvert = nullptr; }
    if (g_cursorPS)          { g_cursorPS->Release();          g_cursorPS          = nullptr; }
    if (g_cursorVS)          { g_cursorVS->Release();          g_cursorVS          = nullptr; }
    g_cursorTexW = 0;
    g_cursorTexH = 0;

    // YUV conversion shaders and RTVs.
    if (g_yuvVS)    { g_yuvVS->Release();    g_yuvVS    = nullptr; }
    if (g_sdrYPS)   { g_sdrYPS->Release();   g_sdrYPS   = nullptr; }
    if (g_sdrUVPS)  { g_sdrUVPS->Release();  g_sdrUVPS  = nullptr; }
    if (g_hdrYPS)   { g_hdrYPS->Release();   g_hdrYPS   = nullptr; }
    if (g_hdrUVPS)  { g_hdrUVPS->Release();  g_hdrUVPS  = nullptr; }
    if (g_toneMapCB)   { g_toneMapCB->Release();   g_toneMapCB   = nullptr; }
    if (g_sdr2hdrYPS)  { g_sdr2hdrYPS->Release();  g_sdr2hdrYPS  = nullptr; }
    if (g_sdr2hdrUVPS) { g_sdr2hdrUVPS->Release(); g_sdr2hdrUVPS = nullptr; }
    if (g_hdr2sdrYPS)  { g_hdr2sdrYPS->Release();  g_hdr2sdrYPS  = nullptr; }
    if (g_hdr2sdrUVPS) { g_hdr2sdrUVPS->Release(); g_hdr2sdrUVPS = nullptr; }
    if (g_nv12YRtv) { g_nv12YRtv->Release(); g_nv12YRtv = nullptr; }
    if (g_nv12UVRtv){ g_nv12UVRtv->Release();g_nv12UVRtv= nullptr; }
    if (g_p010YRtv) { g_p010YRtv->Release(); g_p010YRtv = nullptr; }
    if (g_p010UVRtv){ g_p010UVRtv->Release();g_p010UVRtv= nullptr; }

    // HDR intermediate texture (now BIND_RENDER_TARGET, not UNORDERED_ACCESS).
    if (g_hdrYUAV)    { g_hdrYUAV->Release();    g_hdrYUAV    = nullptr; }
    if (g_hdrUVUAV)   { g_hdrUVUAV->Release();   g_hdrUVUAV   = nullptr; }
    if (g_hdrP010Tex) { g_hdrP010Tex->Release();  g_hdrP010Tex = nullptr; }
    if (g_hdrCS)      { g_hdrCS->Release();       g_hdrCS      = nullptr; }
    g_nvencInputTex = nullptr; // borrowed from NvEncoderD3D11 — do NOT Release

    if (g_vpOutView)    { g_vpOutView->Release();    g_vpOutView    = nullptr; }
    if (g_vp)           { g_vp->Release();           g_vp           = nullptr; }
    if (g_vpEnum)       { g_vpEnum->Release();       g_vpEnum       = nullptr; }
    if (g_videoContext) { g_videoContext->Release(); g_videoContext = nullptr; }
    if (g_videoDevice)  { g_videoDevice->Release();  g_videoDevice  = nullptr; }

    if (g_nvEncoder) {
        std::vector<NvEncOutputFrame> vFlush;
        g_nvEncoder->EndEncode(vFlush);   // flush any trailing packets
        g_nvEncoder->DestroyEncoder();
        delete g_nvEncoder;
        g_nvEncoder = nullptr;
    }
    // Bench-only resources; the recon texture was unregistered by DestroyEncoder.
    g_reconActive = false;
    if (g_reconTex)        { g_reconTex->Release();        g_reconTex        = nullptr; }
    if (g_benchStageSrc)   { g_benchStageSrc->Release();   g_benchStageSrc   = nullptr; }
    if (g_benchStageRecon) { g_benchStageRecon->Release(); g_benchStageRecon = nullptr; }
    if (g_context) { g_context->Release(); g_context = nullptr; }
    if (g_device)  { g_device->Release();  g_device  = nullptr; }

    ShimLog("✅ Cleanup complete.\n");
    // Reset per-session state so the next InitEncoder always starts from a
    // known-zero baseline — prevents stale g_isHdr from leaking across
    // reconnects when CleanupEncoder is called without a matching InitEncoder.
    g_isHdr            = false;
    g_hdrMetadataReady = false;
    g_encoderCodec     = 0;
    g_encoderFps       = 60;
    g_encWidth         = 0;
    g_encHeight        = 0;
    g_captureFmt       = DXGI_FORMAT_UNKNOWN;
    // Capture-side cache: the next session re-reads it from its own source
    // texture (a stale pointer match here would skip that re-read).
    g_lastSrcTex       = nullptr;
    g_capWidth         = 0;
    g_capHeight        = 0;
    g_capFmt           = DXGI_FORMAT_UNKNOWN;
    g_dstX = g_dstY = g_dstW = g_dstH = 0;
    g_letterboxed      = false;
    return 0;
}

// ==================== LONG-TERM REFERENCE RECOVERY ====================
//
// Non-zero return = the NEXT encoded frame will reference a long-term reference
// instead of the frame before it, repairing the client without a keyframe.
// Zero = no usable long-term reference exists and the caller must force an IDR,
// which is exactly the behaviour that existed before LTR.
//
// Slot choice is the whole correctness question, because referencing a picture
// the client does not hold produces a frame it cannot decode:
//
//   * With an acknowledgement (Echo reports decoded frame indices through
//     NotifyLtrAcked), pick the NEWEST slot at or below the acknowledged index.
//     Newest is right here because it is provably held, and the closer the
//     reference the cheaper the repair frame.
//   * Without one (Moonlight has no such message), pick the OLDEST live slot.
//     It is the one most likely to have arrived, and it is deliberately the
//     opposite choice: with no proof, age is the only evidence available.
// Encode thread only, from DrainRepairQueue -- no longer exported: Rust queues
// repairs with QueueRepair and never arms LTR itself.
static int ArmLtrRecovery() {
    if (!g_nvEncoder || !g_ltrActive) return 0;

    const uint64_t acked = g_ltrAckedFrame.load();
    uint32_t chosen      = 0;
    uint64_t chosenFrame = 0;

    for (uint32_t i = 0; i < kLtrNumFrames; ++i) {
        const uint64_t f = g_ltrSlotFrame[i];
        if (f == 0) continue;                 // slot never marked, or cleared by an IDR
        if (acked != 0) {
            if (f > acked) continue;          // client has not confirmed this one
            if (chosenFrame == 0 || f > chosenFrame) { chosen = 1u << i; chosenFrame = f; }
        } else {
            if (chosenFrame == 0 || f < chosenFrame) { chosen = 1u << i; chosenFrame = f; }
        }
    }
    if (chosen == 0) {
        ShimLog("[LTR] no usable long-term reference (acked=%llu) — caller must send an IDR\n",
               (unsigned long long)acked);
        return 0;
    }
    g_ltrUsePending.store(chosen);
    ShimLog("[LTR] armed recovery against frame %llu (slot bitmap 0x%x, acked=%llu)\n",
           (unsigned long long)chosenFrame, chosen, (unsigned long long)acked);
    return 1;
}

// Echo only: the client decoded everything up to and including this wire frame
// index. Monotonic -- a late or reordered report must never walk the watermark
// backwards, because that would retire a reference the client demonstrably has.
extern "C" __declspec(dllexport) void NotifyLtrAcked(uint64_t frame_index) {
    uint64_t prev = g_ltrAckedFrame.load();
    while (frame_index > prev &&
           !g_ltrAckedFrame.compare_exchange_weak(prev, frame_index)) {
    }
}

// Whether the frame just encoded was an LTR recovery frame.
extern "C" __declspec(dllexport) int LastFrameWasLtrRecovery() {
    return g_lastFrameLtrRecovery.load() ? 1 : 0;
}
