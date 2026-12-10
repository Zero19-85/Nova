# HANDOFF — Echo for Xbox (UWP)

**Status (2026-12-10): PUBLISHED ON THE MICROSOFT STORE** as **Echo Stream
Client**, Store ID `9NBGGQF3D377`. The current package is 0.1.5.0 (§22's rule
still applies: the fourth version field must stay 0). Shipped and validated:
4K120 HEVC Main10 / HDR10 at up to ~84 Mbps continuous (§21), controller rumble,
the Opus microphone with auto-reconnect and the Menu + View overlay slider
(§22), Wake-on-LAN from an offline card (§23), the console kept awake while
streaming (§19), and duplicate input filtering (controller VKs dropped,
0.1.5.0). The September status below is kept as the record of how it got there.

**Status (2026-09-10): LIVE ON HARDWARE AT 4K120.** The console discovers the
host over mDNS, pairs with a PIN, and decodes 3840x2160@120 HEVC in hardware
onto a headless virtual display, with mouse, keyboard and controller reaching
the PC. Clean picture, low latency, no flashing, no frame backlog.

The dashboard is **gesture-driven** as of Phase 3 (§13): no Stream or Pair
buttons, A opens an inline app drawer or launches Virtual Desktop, Start carries
the menu. **A is read from the pad thread, not from XAML — §13.3, and read it
before touching any dashboard input.**

120 fps needed FFmpeg driving D3D11VA directly — Media Foundation hands this app
container no hardware decoder at all (§12.1) — plus a frame queue sized in time
rather than frames (§12.2c). Both are live-confirmed.

What is settled, in one place:

| | |
|---|---|
| Stream | 3840x2160 **@120** HEVC, app 5 (headless Virtual Desktop) — §12.2c |
| Frame rate | 120 via FFmpeg/D3D11VA; no ceiling is enforced any more — §12.1, §13.7 |
| Resolution | the console's **HDMI output** size, never the swap chain's — §4b.1 |
| Present | `SyncInterval 0`, `FLIP_DISCARD`, frame-latency 1, never queue — §4b.3 |
| Pointer | `CreateCoreIndependentInputSource` on a high-priority pool thread — §6.1 |
| Pad | 250 Hz on a high-resolution timer — §6.2 |
| Mouse mode | **client-side**, Menu+View, chord swallowed — §6.3 |
| Overlay | hold **Menu+View** 700 ms; a tap toggles mouse mode — §6.4, §12.2b |
| Live re-mode | `echo_set_display` → the Worker's `apply_hot_display_mode` — §4c |
| Dashboard **A** | from the **pad thread**, never XAML; tap = drawer, tap-tap = Virtual Desktop — §13.3, §13.4 |
| Dashboard **Start** | the menu: Stop Stream, Stream, Pair, Settings — §13.4 |
| Leaving a stream | `echo_detach` — the host **holds** its display; only Start → Stop Stream releases it — §13.5 |
| Pairing | Start menu only, and it does **not** auto-launch — §13.6 |
| Chrome | authored at 3840x2160, scale **measured** not assumed — §13.2 |
| Decode ceiling | **deleted** — the panel rate advises, nothing vetoes — §13.7 |

**Live:** game audio to the TV (§15.1) and 4K120 HDR10 (§14), with the
dashboard kept SDR (§15.2). **Not done:** the microphone — the slider in
Settings is still a placeholder (§13.9, §5).

**Before touching the video or input path, read §4b.** Four separate blank
screens paid for the rules in it, and three of them looked like something other
than what they were.

### Milestone 1, kept because it is the linkage evidence

```
0 abi          ok
1 heap/crt     ok
2 filesystem   ok      LocalState is writable
3 udp socket   ok      UDP binds inside the container
4 identity     ok      d0493a41…cb2789   ← this console's Echo identity
```

**Stage 4 is the one that mattered**, and it passed: `ring` + `getrandom` reach
entropy through `ProcessPrng`/`RtlGenRandom` inside the app container, and
rcgen wrote an RSA-2048 key pair into `LocalState`. That was the only remaining
failure mode that would have forced a design change rather than a fix.

That fingerprint is **real, persistent client identity** — the same one pairing
puts into the host's `nova_paired.json`. It is generated once per install and
survives app restarts and upgrades.

This is the authority for the Xbox client, the way `HANDOFF_ECHO_ANDROID.md` is
the authority for the Android one. `CLAUDE.md` covers the **host**; almost
nothing in it applies here.

---
## 1. The shape of it

Echo on Xbox is the third shell around one core. It is not a new client.

```
        ┌──────────────────────── shared, already written ────────────────────┐
        │  nova-core     protocol + identity: STUN, RUDP, AES-GCM, relay      │
        │  echo-client   session, control, FEC, decrypt, gate, handover,      │
        │                frames (the queue), audio playout, input builders    │
        └────────────────────────────────────────────────────────────────────┘
             ▲                        ▲                          ▲
    echo-client/main.rs        echo-android              echo-xbox   ← NEW
       (headless CLI)         (JNI → Kotlin)          (C ABI → C++/WinRT)
                                     │                          │
                              MediaCodec, AudioTrack     Media Foundation,
                              AudioRecord, NsdManager    XAudio2, AudioGraph,
                                                         Windows.Gaming.Input
```

**Everything protocol-shaped is already done.** The Xbox port writes no
networking, no FEC, no crypto, no reassembly, no jitter buffering, and no
reconnect logic. It writes a decoder, a renderer, two audio paths, an input
reader, and a UI.

That is not an aspiration — `echo-xbox/src/lib.rs` is 1,200 lines of which zero
are protocol. It is the same file as `echo-android/src/lib.rs` with JNI swapped
for a flat C ABI, which is exactly how much a new platform should cost.

### What the port gets for free by being an Echo client

Worth stating plainly, because `xbox-port-open-questions` in memory raised it as
an open question and the answer is now known:

| Feature | Moonlight on Xbox | Echo on Xbox |
|---|---|---|
| Loss repair | a full 4K keyframe, every time | **RFI → LTR → IDR ladder** |
| Reconnect across a network change | reconnect from scratch | handover supervisor, decoder untouched |
| Media encryption | none | whole-frame AES-GCM |
| Audio frame size | 5 ms | 20 ms (fewer packets, less overhead) |
| Client feedback to the host | none this client sends | `feedback_channel` acks, tag `0xE6` |

The Tier 1 LTR work (`7b8d25a`) delivers on Echo and **not** on Moonlight,
because Moonlight-on-Xbox sends zero `PT_INVALIDATE_REF_FRAMES` against 127 IDR
requests. The acknowledgement watermark that makes LTR safe is emitted from
`echo-client/src/receiver.rs:663` — inside the shared core. So this port
inherits keyframeless recovery by existing, and **Tier 1 finally gets exercised
here.** That is the single strongest argument for Echo-on-Xbox over pointing
Moonlight at Nova.

---

## 2. Decision: C++/WinRT, not C#

Four reasons, in the order they mattered.

1. **The frame path.** `echo_fill_buffer` writes a frame directly into the
   pointer from `IMFMediaBuffer::Lock`. That is one copy, into memory the
   decoder already owns. From C# the same path is a pinned array plus marshalling
   per frame, at 120 fps, forever.
2. **`ISwapChainPanelNative` is a COM interface.** Binding a DXGI swap chain to a
   `SwapChainPanel` from C# needs a hand-written interop shim anyway — so the
   C# route ends up with a C++ component in it regardless.
3. **.NET Native.** UWP C# on a console compiles through the .NET Native
   toolchain, with its own build times and its own quirks around P/Invoke and
   generics. C++/WinRT has none of that.
4. **Precedent.** `moonlight-xbox-dx` is C++/WinRT with a hardware decoder and a
   swap chain on Xbox. It is the proof that this combination works on the target.

The bridge is a flat C ABI rather than a WinRT component, so if the UI half ever
does move to C#, it moves with a `DllImport` and no rewrite.

---

## 3. Decision: how the Rust links — and the measurement behind it

This was the riskiest unknown and it is now settled empirically rather than by
argument.

**`echo-xbox` builds as a `cdylib` with a statically linked CRT**
(`-C target-feature=+crt-static`), ships inside the `.appx`, and is bound at
load time through its import library.

### The two-CRT rule

A UWP app links the Store CRT (`vcruntime140_app.dll`). A Rust `cdylib` with the
default dynamic CRT links `vcruntime140.dll` — the non-app twin. Both in one
process means two heaps, and a pointer allocated by one and freed by the other is
a corruption bug that reproduces on a console and nowhere else.

Static linking removes the question entirely, and the ABI is designed so it can
never come back:

- **Text out** is `(char* out, int32_t cap)`, returning bytes written or a
  negative code. Never a pointer for C++ to free.
- **Frames out** are written into the caller's locked buffer.
- **Data in** is `(const uint8_t*, int32_t)`, copied before the call returns.
- **There is deliberately no `echo_free`.** If a new entry point seems to need
  one, it is the wrong shape.

### What the DLL actually imports (measured 2026-09-06)

```
api-ms-win-core-synch-l1-2-0.dll   WaitOnAddress, WakeByAddress{All,Single}
ws2_32.dll                         WSASocketW, bind, sendto, recvfrom, WSAIoctl, …
kernel32.dll                       the usual
ntdll.dll                          NtCreateFile, NtReadFile, NtWriteFile,
                                   NtDeviceIoControlFile, NtCancelIoFileEx,
                                   RtlNtStatusToDosError
bcryptprimitives.dll               ProcessPrng
ADVAPI32.dll                       SystemFunction036  (= RtlGenRandom)
```

Read that list carefully, because it is the whole app-container risk assessment:

- **No `vcruntime140.dll`, no `msvcp140.dll`.** `crt-static` did its job. Re-run
  `build-bridge.ps1 -Imports` after any dependency bump; a vcruntime appearing
  there is the one result that invalidates this design.
- **`ntdll` is Rust's `std::fs`**, not anything exotic. These resolve inside an
  app container — `ntdll` is always mapped. They bypass the Win32 layer but not
  the container's ACLs, so a write outside `LocalState` still fails with
  access-denied, which is the behaviour we want anyway.
- **`ProcessPrng` and `SystemFunction036` are `getrandom`'s two Windows
  backends.** `ProcessPrng` is the modern, app-container-friendly one and is
  preferred at runtime; `RtlGenRandom` is the fallback. Two paths to entropy,
  which is why probe stage 4 is expected to pass.
- **No `dbghelp`**, so nothing tries to symbolicate a panic backtrace. Panics are
  caught at every boundary and reported as strings.

### Alternatives considered and rejected

| Option | Why not |
|---|---|
| `x86_64-uwp-windows-msvc` target | Tier 3. Needs nightly and `-Z build-std`; this workspace is on stable 1.96. Solves a problem the import table says we do not have. |
| Rust `staticlib` linked into the exe | Forces the whole app to `/MT`, which is not the supported configuration for a UWP app. The DLL keeps the CRT boundary at a place we control. |
| Dynamic CRT + ship `vcruntime140.dll` | Works, but puts two CRTs in the process on purpose. Fine until the day somebody adds an entry point that returns a pointer. |

### Provider: `ring`, not `aws-lc-rs`

`ring` builds its C through the `cc` crate, which honours `crt-static` and emits
`/MT` objects to match. `aws-lc-rs` builds through cmake, which does not. Same
conclusion the Android build reached, arrived at from the opposite direction.

`echo-xbox` is therefore a workspace **member but not a default member** —
identical to `echo-android`, and for the identical reason: a bare
`cargo build --release` that included it would unify `nova-core/ring` into the
host build and link two crypto providers into `nova-server.exe`.

---

## 4. Video: Media Foundation → D3D11 → SwapChainPanel

The path, end to end:

```
echo_fill_buffer  →  IMFSample (Annex-B HEVC)  →  hardware HEVC decoder MFT
                                                          ↓
                       ID3D11Texture2D (NV12) via IMFDXGIBuffer
                                                          ↓
                       NV12 → RGB pixel shader, drawn to the back buffer
                                                          ↓
                       IDXGISwapChain1::Present1  →  SwapChainPanel
```

### Getting the decoder

`MFTEnumEx(MFT_CATEGORY_VIDEO_DECODER, MFT_ENUM_FLAG_HARDWARE |
MFT_ENUM_FLAG_SORTANDFILTER, {MFMediaType_Video, MFVideoFormat_HEVC}, nullptr)`,
then take the first result. Six things decide whether this is a 10 ms decoder or
a 60 ms one:

1. **`MF_LOW_LATENCY = TRUE`** on the MFT's attributes, and
   `CODECAPI_AVLowLatencyMode` through `ICodecAPI`. Without it the decoder holds
   frames to reorder them — for a stream with no B-frames, that is pure added
   latency. This is the single biggest lever on the whole client.
2. **The D3D11 device needs `D3D11_CREATE_DEVICE_VIDEO_SUPPORT`**, and
   `ID3D10Multithread::SetMultithreadProtected(TRUE)` is **mandatory** — the MFT
   decodes on its own threads and shares our device context. Skipping it produces
   corruption that looks like a network fault.
3. **`MFT_MESSAGE_SET_D3D_MANAGER`** with an `IMFDXGIDeviceManager` wrapping that
   device, sent *before* setting media types. Out of order it silently falls back
   to software decoding, and the symptom is high CPU and a stream that keeps up
   at 1080p but not 4K.
4. **`MFVideoFormat_HEVC`, not `MFVideoFormat_HEVC_ES`.** Nova emits Annex-B with
   start codes — the host log proves it (`["VPS","SPS","PPS","IDR_W_RADL"]`), and
   `MFVideoFormat_HEVC` is the byte-stream subtype. The `_ES` variant expects
   length-prefixed NALs and will decode nothing.
5. **Mark keyframes.** `meta[1]` bit 0 from `echo_fill_buffer` →
   `MFSampleExtension_CleanPoint`. After any gap, also set
   `MFSampleExtension_Discontinuity` so the decoder does not try to conceal
   against references it never had.
6. **Timestamps come from the wire frame index**, already scaled to 100 ns units
   in `meta[2]`. They only have to increase. Do not substitute a receive clock —
   that encodes our own jitter into the stream.

### The swap chain

`CreateSwapChainForComposition` (not `ForHwnd` — there is no HWND in UWP), then
`ISwapChainPanelNative::SetSwapChain`. Settings that matter:

- `DXGI_SWAP_EFFECT_FLIP_SEQUENTIAL`, `BufferCount = 2`.
- `DXGI_SWAP_CHAIN_FLAG_FRAME_LATENCY_WAITABLE_OBJECT` +
  `SetMaximumFrameLatency(1)`, and wait on the object before rendering. This is
  the difference between one and three frames of queued latency.
- Present on the frame's own arrival, not on a timer. The stream is the clock.

**`SwapChainPanel` costs one DWM composition hop** versus
`CreateSwapChainForCoreWindow`. It is the right starting point because it
composes with XAML — the stats overlay, the connecting spinner, and the pairing
PIN all want to be XAML, not hand-drawn text. If measurement later says that hop
matters, the escape hatch is a CoreWindow swap chain with the overlay drawn into
it; that is a milestone-5 question, not a milestone-3 one.

### 4K, and why an Xbox gives an app 1080p by default

Observed on hardware 2026-09-06: milestone 2a rendered at 1080p and dropped the
TV's output mode to 1080p with it. That is the console behaving as designed — it
treats a UWP app as a media player, not a title — and it has two separate halves
that must both be fixed:

1. **The console's HDMI output mode.** `HdmiDisplayInformation::
   RequestSetCurrentDisplayModeAsync` is the documented way for an app to take
   that decision back; it is what 4K media apps use. It must run **before** the
   swap chain is created, because it is what makes the composition scale report
   2.0 in the first place. `RequestBestHdmiMode` picks the highest refresh at
   3840x2160 — refresh, not bit depth, because this is a latency path.
2. **The swap chain's size.** An Xbox XAML view is 1920x1080 *logical* whatever
   the TV does. The swap chain must be `logical x compositionScale` with an
   inverse `SetMatrixTransform` to compensate. Size it to the logical size and
   you render 1080p and let the console upscale — a soft picture with no error
   anywhere to explain it.

### ALLM — a negative result, verified

**There is no manifest attribute and no WinRT API that turns on Auto Low Latency
Mode.** Checked against the SDK on this box (10.0.26100.0) rather than assumed:

- `grep -ril "windows.games"` across every `.xsd` in the SDK: **no hits.** The
  suggested `uap:Category="windows.games"` does not exist. The only `game` in
  any manifest schema is `ST_KindValue` in `UapManifestSchema_v4.xsd`, which is
  a *shell file-type Kind* for search and indexing — unrelated.
- `grep -ril "AutoLowLatency|LowLatencyMode|IsGameMode"` across the WinRT
  headers: **no hits.**

ALLM is an HDMI InfoFrame bit the *console* sets, and retail Xbox sets it for
titles the Store classifies as games. A Dev-Mode sideloaded UWP app is an app.
So the levers that actually exist are:

- **Console side:** Settings → General → TV & display options → Video modes →
  "Allow auto low-latency mode" must be on.
- **TV side:** force Game Mode on that HDMI input. For a dev-mode app this is
  the reliable path, and it is what to do today.
- **What we control, which matters more anyway:** `SetMaximumFrameLatency(1)`
  plus the waitable object (one frame in flight, not three), `MF_LOW_LATENCY` on
  the decoder, and matching the highest refresh the TV offers. Those are real
  milliseconds; ALLM mostly removes the TV's own post-processing delay, which
  Game Mode also removes.

Do not spend another session hunting for a manifest flag — the schemas above are
the authority and they do not have one.

### Two more Xbox-specific things nobody expects

- **The TV-safe area.** XAML on a console insets everything by ~48 px so an old
  CRT would not overscan it. For a video stream that is a black frame the user
  cannot explain, plus a scale-down and a re-scale by the TV. The opt-out is
  `ApplicationView::SetDesiredBoundsMode(ApplicationViewBoundsMode::UseCoreWindow)`
  and it is already in `App.cpp`.
- **`HdmiDisplayInformation`.** A console can be told to switch the HDMI output
  mode to match the stream — resolution, refresh, and HDR — via
  `RequestSetCurrentDisplayModeAsync`. This is the Xbox's version of the host's
  display-mode matching and it removes a scaler from the path. It is also how
  the client learns what the TV is really being fed, which is what the stream
  size is taken from - see 4b.1. No other Echo platform has this lever.
  **It does not follow that the console can DECODE what it can display** -
  see 4b.2, which cost ten sessions to learn.

---

## 4b. The settled hardware limits, and the two mistakes that found them

Everything in this section was paid for in blank screens. Read it before
changing what the client asks the host for, or how the renderer presents.

### 4b.1 Ask the host for the SCREEN's size, never the swap chain's

An Xbox composes a XAML app's surface at **1920x1080 logical whatever the TV is
doing**. Sizing the stream request from the back buffer therefore asked a 4K
console for a 1080p desktop and upscaled it, which is why the first working build
was stuck at 1080p with a 4K TV and a host perfectly willing to serve 4K.

The stream size now comes from `HdmiDisplayInformation::GetCurrentDisplayMode()`,
**read back after the mode request rather than inferred from it** — asking for 4K
and being refused leaves the TV at 1080p, and a client that believed its own
request would demand four times the pixels the panel can show. That is what
`HdmiOutcome` exists for. The renderer scales whatever arrives into whatever
surface XAML gives it, which it was already doing for free.

### 4b.2 The panel's refresh rate is NOT the decodable frame rate — the DIAGNOSIS stands, the CEILING is GONE

**Superseded 2026-09-10, see §13.7.** The pixel-rate budget described below has
been **deleted from the code**: §12.1 explained the ten blank sessions as Media
Foundation handing the app container a *software* decoder, so 520M px/s
described that decoder and never this console. The reasoning is kept because the
failure mode is real and worth recognising; the mechanism is not. Today the
panel rate advises and nothing vetoes. `g_maxDecodePixelRate` and
`DecodableFps` no longer exist — do not go looking for them.

Conflating those two cost **ten consecutive sessions of blank screen**, and the
host was flawless through every one of them: VDD at 3840x2160@120 primary
headless, WGC at 4K, `NVENC READY (hevc @ 3840x2160, 39488 Kbps, 120 fps)`, IDR
on the wire, RTT 5–17 ms, input flowing. A 120 Hz TV had made the client ask for
4K120, and **the Xbox HEVC decoder produces nothing at all from it.**

So the frame rate comes from a **pixel-rate budget**
(`g_maxDecodePixelRate`, 520M px/s in `MainPage.cpp`), and the display refresh
only ever caps it:

| mode | pixel rate | |
|---|---|---|
| 4K120 | 995M px/s | over budget → refused, falls to 60 |
| 4K60 | 498M px/s | fine |
| 1440p120 | 442M px/s | fine |
| 1080p120 | 249M px/s | fine |

A budget rather than a table of known-good modes, because the overlay lets a user
pick any resolution and every combination has to land somewhere sensible without
being enumerated. `DecodableFps` is applied at startup **and** in the overlay, so
choosing 4K and then 120 by hand cannot reproduce it.

**520M is an inference, and as of 2026-09-08 it is no longer the only word.**
What those ten sessions established is that 4K120 produced nothing. What they
did *not* establish is why — a decode block that cannot do the pixel rate and a
Media Foundation transform that declines to try are indistinguishable from a
sofa, and they point at completely different work. `HevcDecoder::Probe` now
reads `MF_VIDEO_MAX_MB_PER_SEC` off the transform and asks `ID3D11VideoDevice`
for a 4K HEVC decoder configuration; `AdoptProbedBudget` replaces the guess when
the decoder declares anything, and the overlay's **Decode limit** button lifts
it for a deliberate test. See "Phase 2" at the end of this document.

**The diagnostic signature is the part to remember.** A client that cannot decode
what it is sent asks for **one keyframe at session start and then goes silent** —
`echo_fill_buffer` keeps delivering, `Submit` keeps succeeding, and nothing
upstream notices. Contrast the Android MediaCodec wedge, where a client that
stops *consuming* floods the host with keyframe requests. One request then
silence means the decoder is eating frames and producing nothing; a flood means
the queue is overflowing. They look identical from the sofa and opposite in the
log.

### 4b.3 Never queue decoded frames

The renderer originally took exactly one decoded frame per iteration and paid a
vblank for it (`Present1(1, …)`). That drains the MFT at the display's refresh
rate and no faster, so any burst — a hiccup, a slow present, a stream above the
panel's refresh — became **permanent** latency: the backlog could never shrink.
The symptom was video that lagged input and then visibly raced to catch up.

`HevcDecoder::TryGetFrame` now returns the **newest** decoded picture and
discards everything behind it. The drop policy lives at the queue, not in the
renderer.

**It loops `ProcessOutput` until `MF_E_TRANSFORM_NEED_MORE_INPUT`, and must not
be gated on `GetOutputStatus`.** A hardware MFT is not required to implement that
call and the Xbox HEVC decoder does not — it answers `E_NOTIMPL`, which reads as
"nothing ready" and is indistinguishable from an empty decoder. **The only
reliable way to learn whether a frame is waiting is to ask for it.**

`Submit`'s `MF_E_NOTACCEPTING` arm was also backwards: it dropped the *newest*
frame to preserve a queue of older ones, so the backlog defended itself. It now
discards what is queued and takes the new frame.

Presentation is `SyncInterval = 0` with `DXGI_SWAP_EFFECT_FLIP_DISCARD` — flip
*sequential* presents every buffer in order, so interval 0 alone would still have
enqueued one. `DXGI_PRESENT_ALLOW_TEARING` is queried via
`CheckFeatureSupport(DXGI_FEATURE_PRESENT_ALLOW_TEARING)` and used only if
offered; on a composited `SwapChainPanel` the compositor owns the scanout, so do
not expect it. The frame-latency waitable at `SetMaximumFrameLatency(1)` is the
only pacer.

### 4b.4 A failed present must never be fatal

`if (FAILED(Present1(...))) break;` made one refused present a **permanently**
blank screen: the render thread exited, nothing restarted it, and the XAML layer
above kept drawing perfectly — so the app looked completely alive and the video
simply never appeared.

`SyncInterval` is now a variable that degrades 0 → 1 on `DXGI_ERROR_INVALID_CALL`
(a composition swap chain may refuse "show this immediately"), only
`DEVICE_REMOVED`/`DEVICE_RESET` ends the thread, and the last present HRESULT is
readable from the UI.

### 4b.5 Do not hide the only diagnostic behind a gesture

`fed / decoded / drawn / dropped` were being counted correctly through every one
of those blank sessions, and they name the stuck stage exactly — but they lived
behind an overlay button nobody had a reason to press, so the app showed a plain
background and said nothing.

`NoVideoPanel` now appears whenever a session is live and nothing has ever been
drawn, and says which stage is stuck **in words**. It disappears on the first
drawn frame. If a future change adds a stage, add it to that panel.

---

## 4c. Live resolution changes

The client can re-mode the host display mid-session — no restart, desktop and
windows untouched. `echo_set_display` → `Uplink::control` → the host's
`set_display` RPC → `ControlMsg::SetDisplayMode` → the Worker's
`apply_hot_display_mode`.

**The client sends `force`, and that is a claim about its own decoder.**
`handle_set_display` refuses a mid-session change by default because a Moonlight
client builds its decoder once at ANNOUNCE and a geometry change under it yields
a black frame with a green region (live 2026-08-10). Media Foundation is not that
decoder: an HEVC MFT answers a resolution change with
`MF_E_TRANSFORM_STREAM_CHANGE` and renegotiates its output type. **If the C++
side ever stops handling that message, this call must stop sending `force`.**

One trap found while building it: `TryGetFrame` reused `m_outputSample` across a
stream change, and its buffer was allocated for the *old* `cbSize`. Growing
1080p → 4K on the software path would have handed the decoder a buffer a quarter
of the size it needed, forever. Hardware decoders provide their own samples and
never take that branch — which is exactly why it would have gone unnoticed until
somebody streamed to a machine without one.

Host side, `VirtualDisplay::reconfigure_active` re-modes in place (CCD
`force_resolution` + read-back) rather than running the full
`activate_for_stream`. **MttVDD reads `vdd_settings.xml` when the devnode starts
and never again**, so a mode that is new to this devnode generation will not
commit now; `configure_mode` still runs so the *next* activation can reach it,
and the read-back turns "not advertised" into an honest error instead of a
success that changed nothing.

## 5. Audio: the fact that shapes both directions

**Windows ships an Opus *decoder* but no Opus *encoder*.** Android hands
`MediaCodec` the work in both directions; Xbox cannot.

So the Opus codec moves into the bridge, and the ABI changes shape to match:

| | Android | Xbox |
|---|---|---|
| Downstream | `echo_poll_audio` → Opus packet → MediaCodec → AudioTrack | Opus packet → **decode in Rust** → PCM → XAudio2 |
| Upstream | AudioRecord → MediaCodec → `echo_send_mic(packet)` | AudioGraph → PCM → **encode in Rust** → `echo_send_mic` |

The entry points as written today pass **encoded Opus packets**, identical to
Android — `echo_poll_audio` returns one, `echo_send_mic` takes one. That is
deliberate: it costs nothing now and keeps the two bridges the same shape. When
milestone 4 lands, add `echo_poll_audio_pcm` / `echo_send_mic_pcm` alongside them
behind an `opus` feature on the crate; do not change the existing two.

- **Downstream renderer: XAudio2.9** (`xaudio2_9.lib`, in the OS on Xbox). A
  source voice with a submitted-buffer queue matches the pull model exactly:
  the voice asks for the next 20 ms, `echo_poll_audio` answers, and the four
  step codes map onto submit / conceal / submit-silence / idle.
- **Upstream capture: `AudioGraph`** with `CreateDeviceInputNode` and an
  `AudioFrameOutputNode`, `QuantumSizeSelectionMode = LowestLatency`. Simpler
  than WASAPI on UWP and it hands over float32 frames on a fixed quantum.
  Convert to i16, accumulate to 20 ms, encode, send.
- **20 ms, not 5.** Echo sessions negotiate 20 ms audio frames host-side
  (`CLAUDE.md`, top). Match it or the jitter buffer's arithmetic is wrong.
- **`AUDIO_CONCEAL` is not `AUDIO_SILENCE`.** A concealed frame is the decoder's
  guess at audio that existed; silence is the absence of any. Rendering both as
  quiet is fine — collapsing the *codes* is not, because it destroys the only
  signal that separates packet loss from an empty buffer.
- **The headset mic on a console is a live unknown.** The `microphone`
  capability is declared, but whether the chat headset is available to a UWP app
  while party chat holds it is untested. If it is contested, try
  `MediaCategory::Communications`. Do not assume; measure.

---

## 6. Input — LIVE (2026-09-07)

Two threads, neither of them the UI thread, and one hard-won manifest line.

### 6.0 The console's own cursor has to be switched off first

`App::App()` sets
`RequiresPointerMode(ApplicationRequiresPointerMode::WhenRequested)`.

An Xbox puts every XAML app into "mouse mode" by default: it draws a system
cursor, steers it with the **left stick**, and converts the pad into pointer
input before the app sees any of it. For a launcher that is a kindness. For a
client that forwards a controller to a PC it fails three ways at once — the left
stick never reaches the game, there are two cursors on screen (the console's and
the host's), and the console's pointer emulation adds latency to input that
already has a network trip ahead of it.

`WhenRequested` means "give me raw gamepad input; synthesise a pointer only for a
page that asks". No page here asks. **A real USB mouse is unaffected** — this
governs the emulated pointer, not physical pointer devices.

It must be set in the constructor. `OnLaunched` is already too late.

### 6.1 Pointer: `CreateCoreIndependentInputSource`, on a high-priority thread

XAML pointer events queue behind layout, animation and every `RunAsync` the app
posts. On a page presenting 60 frames a second that is a variable few
milliseconds on every mouse move — which is what a cursor feels like when its
latency is not constant.

`SwapChainPanel::CreateCoreIndependentInputSource` hands raw pointer input to a
thread of the app's choosing. **It must be created on the thread that will pump
it**, so the creation, the handlers and `Dispatcher().ProcessEvents()` all live
inside one `ThreadPool::RunAsync` work item at `WorkItemPriority::High`. Wiring
it up from `Start()` would bind it right back to the UI thread it exists to
escape.

Positions are sent **absolute** (`echo_send_input` kind 2), not relative: this is
a desktop on a television, so where the pointer sits on the panel is where it
belongs on the remote screen. Relative deltas accumulate rounding and drift away
from the cursor the user can see. The panel's logical size is pushed in from the
UI thread (`SetSurfaceSize`) because the input thread cannot read `ActualWidth`.

A release cannot read its own button off `PointerPointProperties` — by the time
it fires they all report "not pressed" — so the bridge keeps the set it believes
is down and derives the release from the difference.

The keyboard stays on the UI thread deliberately. It is the one input whose
latency nobody can feel (a keystroke has already waited on a human), and
`CoreWindow` is the only place UWP reports key state.

### 6.2 Pad: a 250 Hz poll on a high-resolution timer

`Windows.Gaming.Input` is polled, not pushed — there is no event to wait on. The
poll runs at 4 ms on a `CREATE_WAITABLE_TIMER_HIGH_RESOLUTION` timer: **the
default Windows tick is ~15.6 ms**, so a plain sleep would sample the controller
at 64 Hz while claiming 250 and nothing would report the difference.

Snapshots go out on change, plus a 50 ms re-send while the pad is not at rest.
Input rides an unreliable datagram channel and each packet is a whole state, so
that bound is what stops a lost "stick returned to centre" leaving the host
holding a direction forever.

`xbox/EchoXbox/GamepadInput.h` has the translation table. Two facts worth
repeating:

- **`GamepadButtons` is not XInput's bit layout.** GameStream's low 16
  `buttonFlags` *are* XInput's, bit for bit, which is why the host hands them to
  ViGEm with no table at all. Both are 16-bit flag enums, so a wrong entry
  compiles and produces a controller that works almost right.
- **Menu is START, View is BACK.** This is where a transposed pair comes from.

Sticks are `-1.0..1.0` with **Y positive up**, which matches XInput, so unlike
Android there is no negation. A sign flip reads as inverted look — a preference
someone forgot to expose — rather than as a defect.

### 6.3 Controller mouse mode is CLIENT-side here, and the chord is swallowed

**This reverses what an earlier draft of this document said.** Nova implements
mouse mode host-side in `gamepad_mouse.rs`, and it *is* reachable from Echo — an
Echo pad datagram reaches `input::handle_input_packet`, whose gamepad arm gives
`gamepad_mouse::intercept` first refusal on every frame. It had simply never
fired, because until 2026-09-07 this client sent zero gamepad packets
(`input peak 0/s x0 samples` in every host stats line).

So the chord is **swallowed** in `InputBridge::PadLoop` — Menu and View are
stripped from the snapshot until both are released — and that is load-bearing.
If the chord reached the host, **both implementations would toggle on the same
press**: two cursor drivers integrating the same stick at roughly double speed,
with the host also swallowing the pad so nothing could turn it off again.
Exactly one of them may see the chord, and on this client it is the local one.

Client-side buys something real: the host's driver integrates a stick position it
learns from arriving packets, while this loop integrates one it sampled 4 ms ago,
and the resulting cursor motion never crosses the network — only the pixels it
moved do.

Behaviour is deliberately identical to `gamepad_mouse.rs`, because a user will
meet both and a stick that moves at a different speed depending on which client
is in their hands is a bug nobody can describe:

| | |
|---|---|
| Cursor | right stick |
| Left click | right trigger |
| Right click | left trigger |
| Deadzone | 0.13 |
| Speed at full deflection | 1600 px/s |
| Response curve | squared |
| Trigger threshold | 96/255 |

Two rules carried over from the host implementation, both real hazards:

1. **The pad is neutralised on both toggle edges** — one zeroed snapshot sent,
   not merely "stop sending". Input that stops leaves the host holding what it
   last saw, and what it last saw has Menu held. Games read Menu as pause.
2. **Sub-pixel remainder is carried between ticks.** At 250 Hz, `SendInput`
   moving whole pixels means anything under 250 px/s rounds to zero every tick —
   removing precisely the slow, careful movement a stick is worst at.

### 6.4 The overlay gesture — SUPERSEDED 2026-09-08, see §12.2b

**As of 2026-09-08 both gestures are on the chord**: tap Menu+View to toggle
mouse mode, hold it 700 ms for the overlay. View alone is an ordinary button
again and reaches the PC on the tick it was pressed. What follows describes the
arrangement that replaced, and the press-trap reasoning still applies — it moved
to the chord rather than going away.

~~While streaming there is no on-screen UI at all. Holding **View** for 700 ms
opens the overlay (resolution, frame rate, disconnect, diagnostics); a short
press still reaches the PC.~~

View was **withheld** while it might still become a hold — the same delay-rather-
than-retract trap as the Android client's 60 ms touch press-trap. The first
moment of a gesture is indistinguishable from the start of an ordinary press, and
retraction cannot work: the host has already pressed the button. **That cost
every View press 700 ms, which is why the gesture moved.**

Opening the overlay **parks forwarding** (`SetForwarding(false)`), which sends a
`release-all` first — otherwise the button press that dismisses the panel also
travels to the PC.

---
## 7. Milestones — all green, 2026-09-07

Each had an exit criterion that is a thing you can see, not a thing you believe.

| # | Milestone | Status |
|---|---|---|
| **1** | Hello World + linkage probe | ✅ hardware, 2026-09-06 — five green probe lines, RSA identity generated inside the app container |
| **2** | A picture on the TV | ✅ hardware, 2026-09-06 — native mDNS discovery, PIN pairing, automatic handoff, live HEVC hardware decode |
| **3** | Input | ✅ hardware, 2026-09-07 — mouse, keyboard, controller, and client-side mouse mode |
| **4** | Resolution & pacing | ✅ hardware, 2026-09-07 — 4K60 headless virtual display, live re-mode, no frame queue, no flashing |
| 5 | Audio both ways | **downstream ✅ hardware, 2026-10-07** (§15.1). Mic upstream **not started** — Windows ships no Opus *encoder*, see §5. |
| 6 | HDR10 | ✅ hardware, 2026-10-07 — 4K120 HDR10 (§14), engaged only while streaming (§15.2). |
| 7 | UI parity with Android "Ion" | **behaviour matched, styling not.** Next session. |

**Milestone 1 was the whole point of the probe**, and it paid: every unknown in
this document that could have stopped the project was answered by five lines in
one afternoon, rather than surfacing at video time as a black screen with four
plausible causes.

**Milestone 2's staging was abandoned and that was the right call.** The plan
below split it 2a/2b/2c with a canned clip in the middle, to front-load the
decoder risk. The operator skipped straight to the live pipeline and it worked
first time. The reasoning was still sound — it just turned out the decoder was
not where the risk lived. Every expensive failure in this project since has been
in *pacing and negotiation*, not in decoding: what the client asks for (4b.2),
how frames are drained (4b.3), and what a failed present does (4b.4). Keep the
instinct, aim it one layer up.

| | Step | Answered |
|---|---|---|
| 2a | D3D11 device + swap chain on the `SwapChainPanel` | Yes — a composition swap chain fills the TV; the XAML surface is 1080p logical whatever the panel is (4b.1) |
| 2b | Media Foundation HEVC decode of a canned clip | Skipped |
| 2c | Pair, connect, feed `echo_fill_buffer` into 2b | Yes — worked on the first live attempt |

---


## 8. Files

```
echo-xbox/                          NEW — the bridge crate
  Cargo.toml                        cdylib + rlib, ring, not a default member
  src/lib.rs                        the flat C ABI; no protocol logic
echo-client/src/frames.rs           MOVED here from echo-android (see below)
xbox/
  EchoXbox.sln
  build-bridge.ps1                  builds with +crt-static, stages the DLL
  build-app.ps1                     MSBuild + signing + package verification
  make-assets.ps1                   generates the five placeholder tiles
  packages/                         restored C++/WinRT NuGet (gitignored)
  EchoXbox/
    EchoXbox.vcxproj                x64 only, v143, AppContainerApplication
    Package.appxmanifest            capabilities — read the comments
    EchoBridge.h                    the ABI, as C sees it
    GamepadInput.h                  WinRT buttons → XInput bits
    App.xaml / App.h / App.cpp      full-bleed opt-in, RequiresPointerMode
    MainPage.xaml / .h / .cpp       dashboard, inline app drawer, Start menu,
                                    settings, diagnostics, overlay,
                                    no-video panel, the A gestures (§13)
    VideoRenderer.h / .cpp          D3D11 device, composition swap chain,
                                    HDMI mode, present pacing
    HevcDecoder.h / .cpp            the MFT, and the never-queue drain
    HostDiscovery.h / .cpp          DNS-SD; the advertised fp is a LABEL
    EchoSession.h / .cpp            handle, event pump, feeder, hosts.json
    InputBridge.h / .cpp            core-independent pointer, 250 Hz pad,
                                    mouse mode, the Menu+View chord, and the
                                    dashboard A sink (§13.3)
    MainPage.idl                    the only IDL — see the first-build fixes
    pch.h / pch.cpp
    packages.config                 C++/WinRT NuGet
    Assets/                         the Android icon, redrawn (make-assets.ps1)
    bridge/                         staged DLL + import lib (gitignored)
    AppPackages/                    the .msix output (gitignored)
  dist/                             the sideload zip (gitignored)
```

There is deliberately **no `App.idl`** — see
[the three first-build fixes](#the-three-first-build-fixes) before adding one
back.

### The `frames.rs` move

`echo-android/src/frames.rs` → `echo-client/src/frames.rs`, re-exported from
`echo-android` so `frames::FrameQueue` still resolves there.

The bounded queue's drop policy — small, drop-oldest, re-arm the keyframe gate,
ask for an IDR — is a property of **live streaming**, not of Android. The Xbox
feeder needs precisely the same behaviour, and two copies of a policy that subtle
would have diverged. The workspace's own manifest comment already made this
argument about `echo-client` itself: "the only way to keep them identical is for
there to be one copy."

`cargo check -p echo-client -p echo-android` is clean after the move.

---

## 9. Building it

```powershell
cd xbox
.\build-bridge.ps1 -Imports   # 1. Rust half. -Imports re-verifies the CRT situation
.\make-assets.ps1             # 2. placeholder tiles, once
.\build-app.ps1               # 3. UWP app → signed .msix
```

`build-app.ps1` finds MSBuild through `vswhere`, creates the self-signed
sideload certificate on first run, builds signed Release, and then **verifies
the package** — it fails loudly if `echo_xbox.dll` is not at the package root,
because that particular mistake is invisible until the app refuses to launch on
the console.

### What the toolchain has to have

The decisive artifact is the per-toolset UWP directory:

```
MSBuild\Microsoft\VC\<v170|v180>\Application Type\Windows Store\10.0\
    Platforms\x64\PlatformToolsets\<v143|v145>
```

If that is absent, the "Universal Windows Platform development" workload's C++
tools are not installed, and the failure is an unhelpful message from
`Microsoft.Cpp.Default.props` about the platform toolset. Note that **VS 2026
(v18) builds this project fine**: it resolves the project's `v143` toolset out
of the `v170` tree, so the pin does not need changing. Verified on this box —
VS 2026 Community, Windows SDK 10.0.26100.0, MSVC 14.44.

### C++/WinRT restore without an IDE

`packages.config` needs `nuget.exe`, which is not installed here and which
`msbuild -t:restore` does not cover (that is PackageReference only). A `.nupkg`
is just a zip, so the restore is a download and an extract into
`xbox\packages\` — which is what was done for `Microsoft.Windows.CppWinRT`
**2.0.250303.1** (the last of the 2.0 line; 3.0 is newer but 2.0 is what UWP
XAML is exercised against). Opening the solution in Visual Studio restores it
the normal way instead.

### Signing, and why `signtool verify` "fails"

The certificate subject must equal the manifest's `Publisher` **exactly**
(`CN=Nova`); a mismatch is a late packaging error that talks about the publisher
rather than the certificate. The cert is self-signed, so on this box:

```
SignTool Error: A certificate chain processed, but terminated in a root
    certificate which is not trusted by the trust provider.
```

**That is the expected result, not a failure.** The package *is* signed
(`AppxSignature.p7x` is present and the signer is `CN=Nova`); the root is simply
untrusted here. Installing the `.cer` on the console is what resolves it.

### Sideloading onto the console

Xbox in Developer Mode → Device Portal → **Home → Add**, then supply all three:

| Field | File |
|---|---|
| App package | `EchoXbox_0.1.0.0_x64.msix` |
| Certificate | `EchoXbox_0.1.0.0_x64.cer` — required, the cert is self-signed |
| Dependency | `Dependencies\x64\Microsoft.VCLibs.x64.14.00.appx` |

The VCLibs dependency is not optional and is easy to miss: the app links the
Store CRT dynamically (`VCRUNTIME140_APP.dll`, `MSVCP140_APP.dll`), so the
manifest carries `<PackageDependency Name="Microsoft.VCLibs.140.00">`. If the
console does not already have that framework package, the install fails with an
error about a missing dependency rather than about VCLibs by name. MSBuild
stages the right `.appx` beside the package automatically.

**Deploying to a console:** put the Xbox in Developer Mode, then in the project's
Debugging properties set Debugger to **Remote Machine**, Machine Name to the
console's Device Portal address, and Authentication to **Universal**. F5 deploys
and launches. The Device Portal's file explorer is also how you retrieve
`LocalState` — which is where the identity and any client-side log live, because
a UWP app cannot write beside its executable.

### When a probe stage fails

`MainPage.cpp` stops at the first failure and points here.

| Stage | Failure means | First thing to try |
|---|---|---|
| 0 | The DLL did not load or an export is missing | Confirm `bridge\echo_xbox.dll` is in the `.appx` (`DeploymentContent`), and that `build-bridge.ps1` ran after the last Rust change |
| 1 | The CRT is broken — should be impossible | Re-run with `-Imports`; a `vcruntime140.dll` there is the cause |
| 2 | Filesystem refused | The path must be `ApplicationData::Current().LocalFolder().Path()`. Anything else is denied by the container, correctly |
| 3 | Sockets refused | A missing capability in `Package.appxmanifest`. `internetClientServer` is the one people forget, and it is the one the hole punch needs |
| 4 | Entropy or crypto refused | The interesting one. Report the exact error — it decides whether `ring` needs a different entropy path on this OS |

---

## 10. What is verified, and what is not

Stated plainly, because half of this document is design and the other half is
measurement, and they must not be confused.

**Verified ON THE CONSOLE, 2026-09-07** — operator report, with the host log
agreeing:

- Discovery, PIN pairing, automatic handoff into a stream.
- Live HEVC hardware decode at **3840x2160** on a headless virtual
  display, with the physical monitor released.
- Mouse, keyboard and controller reaching the PC. Host log:
  `⌨️  Echo input/s: 52 datagrams, 19 applied … last inject 2µs`.
- No idle flashing, no frame backlog, stable presentation.
- Install-over-the-top keeps `hosts.json` and the console identity.

**Verified on this box, 2026-09-06:**

- `echo-xbox` compiles, and its 8 unit tests pass.
- The `cdylib` builds with `+crt-static` and links: 3.88 MB.
- Its import table contains no vcruntime — measured with `dumpbin`, listed in §3.
- All 17 `echo_*` exports are present and undecorated.
- `build-bridge.ps1` builds and stages both artifacts end to end.
- `make-assets.ps1` produced the five tiles.
- The `frames.rs` move leaves `echo-client` and `echo-android` compiling.
- **The C++/WinRT app compiles, links, and packages.** MIDLRT, the XAML
  compiler, the C++/WinRT projection, `mdmerge`, and the appx packager all run
  clean; `build-app.ps1` reproduces it from a clean output directory.
- **`EchoXbox.exe` binds the bridge for real** — `dumpbin /IMPORTS` shows
  `echo_xbox.dll` with `echo_probe` and `echo_last_error` (the two milestone 1
  uses; the linker imports only what is referenced).
- **The exe carries the `App Container` DLL characteristic**, so it is a genuine
  UWP binary rather than a desktop one that merely built.
- **The two-CRT prediction is confirmed in the shipped binaries**: the app
  imports `VCRUNTIME140_APP.dll` / `MSVCP140_APP.dll` (the Store CRT) while
  `echo_xbox.dll` imports no CRT at all. The design in §3 was necessary, not
  precautionary.
- **`echo_xbox.dll` is at the package root** and the package is signed —
  asserted by `build-app.ps1` on every build.

### The three first-build fixes

All three were in the hand-written `.vcxproj` / project files, and each is
recorded because the symptom pointed somewhere unhelpful.

1. **`App.idl` had to be deleted.** An empty IDL makes MIDLRT emit an empty
   `.winmd`, and `mdmerge` then fails with `MDM2025: The input directory or file
   … App.winmd is not valid`. The real C++/WinRT template has no `App.idl` at
   all — only classes XAML actually consumes need one, which here is `MainPage`.
2. **`_VSDESIGNER_DONT_LOAD_AS_DLL` had to be defined.** Without it the XAML
   compiler's generated `XamlTypeInfo.g.cpp` emits `VSDesignerCanUnloadNow` and
   `VSDesignerDllGetActivationFactory`, which call `WINRT_CanUnloadNow` /
   `WINRT_GetActivationFactory` — symbols current C++/WinRT does not define for
   an executable. Symptom: `LNK2019` on both, from `XamlTypeInfo.g.obj`. Those
   entry points exist only so the Visual Studio XAML *designer* can load the app
   as a DLL, so an Xbox app loses nothing.
3. **`<Link>echo_xbox.dll</Link>` on the bridge's `None` item.** Without it the
   DLL is packaged as `bridge/echo_xbox.dll`, and the loader does not search
   subfolders for an implicitly-linked DLL — so the package builds, signs,
   deploys, and then **fails at launch** with a missing-dependency error that
   names the app rather than the DLL. Caught by listing the package contents,
   not by the build. `build-app.ps1` now asserts it every time.

**Not verified, and each is a real risk:**

- **Nothing has run on a console.** Every claim in §4 and §5 about Media
  Foundation, XAudio2 and AudioGraph on Xbox is design based on documented
  behaviour, not observation. This is now the *only* large gap.
- **The app container's tolerance of the import table is inferred**, not proven.
  §3 argues these imports resolve; probe stages 2–4 are what will actually
  demonstrate it.
- **UWP memory limits on a console are tighter than on a PC** and vary by
  device and by whether the app is classified as a game. 4K HEVC decode plus a
  swap chain is not small. Worth measuring at milestone 3 rather than assuming.
- **The headset microphone** may be held by system party chat. Untested.

### One local gotcha, already paid for

**PowerShell 5.1 reads a BOM-less `.ps1` as CP1252.** The box-drawing character
`─` (`E2 94 80`) then decodes with `0x94` = a smart double-quote, which opens a
string PowerShell never closes — and the parse error points at a line thirty
lines further down. Both scripts here are saved **UTF-8 with BOM** for this
reason. `deploy.ps1` avoids it by being pure ASCII. Either is fine; silence is
not.

(That sits beside the existing rule in memory: never run `deploy.ps1` with
`2>&1` — PS 5.1 turns cargo's stderr warnings into a terminating error.)

---
## 11. Where to pick this up

The port is live and stable. What remains, in the order it is worth doing:

1. ~~**UI styling to match the Android "Ion" dashboard.**~~ Landed 2026-09-08
   (§12.2) and reworked on hardware across Phase 3 (§13): true black, two
   accents, a 4K design space, and a gesture-driven dashboard. What is left is
   the list in §13.9 — the accordion's feel, the drawer's focus path, and
   confirming the field really is black.
2. ~~Downstream audio~~ — live 2026-10-07 (§15.1). ~~HDR10~~ — live (§14, §15.2).
3. ~~**The microphone.**~~ LIVE 2026-10-07 (§16). Was: the one remaining direction, and the one with the real
   design question: Windows ships no Opus encoder, so the codec goes in the
   bridge (an `echo_send_mic_pcm` beside `echo_send_mic`, §5). Note the FFmpeg
   build has no Opus *encoder* either -- FFmpeg's native one is experimental;
   libopus is the safe choice. Capture is `AudioGraph` (§5).

### Before changing anything in the video or input path

Read **§4b** first. Every rule in it was paid for with a blank screen, and three
of the four failures looked like something other than what they were:

- a stream stuck at 1080p that was the client asking wrongly, not the host;
- ten blank sessions from a frame rate the panel could show and the decoder
  could not;
- a permanently blank screen from a single refused `Present1`, with a perfectly
  healthy XAML layer on top of it.

The one process rule worth more than any of them: **`fed / decoded / drawn /
dropped` name the stuck stage exactly, and they were hidden behind a button
nobody had a reason to press.** They are on screen now whenever there is no
picture. Keep them there.

---
## 12. Phase 2 (2026-09-08) — the decode probe, Ion, and the overlay's missing control

Branch `phase2-xbox-4k120-ion`. Built and signed; **none of it has run on the
console yet.**

### 12.1 The decode probe — measure the ceiling before porting FFmpeg to lift it

The plan for 4K120 was an FFmpeg + D3D11VA decoder. That may still be the
answer, but it was about to be built on top of an unmeasured premise: **D3D11VA
and the Media Foundation MFT are two front doors onto the same VCN decode
block.** If the wall is the silicon, an FFmpeg port costs a week and buys
nothing. Nobody had asked the hardware.

`HevcDecoder::Probe(device)` asks, in two independent ways:

| | |
|---|---|
| `MF_VIDEO_MAX_MB_PER_SEC` | what the transform **declares**. A macroblock is 16x16, so `× 256` is the pixel rate it is claiming. Zero means it exposes nothing, which is allowed and is itself a result. |
| `ID3D11VideoDevice` | profile enumeration, `CheckVideoDecoderFormat`, and `GetVideoDecoderConfigCount` for HEVC Main at 3840x2160 — **the same questions FFmpeg's d3d11va hwaccel asks when it sets up.** A refusal here means an FFmpeg port hits the identical wall one layer down. |

`DecoderProbe::Report()` ends in a verdict in words, because three lines of
capability numbers are only useful to somebody who already knows what they
imply. It runs at startup, lands in the dashboard log, and is repeated in the
overlay's diagnostics.

Three things came out of writing it. **The first two were deleted on 2026-09-10
(§13.7)** once this probe had explained the sessions that motivated them; they
are kept here because the reasoning is what led to the deletion:

1. ~~**`AdoptProbedBudget`**~~ replaced the inferred 520M with the declared
   number when there was one, and re-decided the frame rate the startup path had
   already picked. It did **not** invent a number when the decoder declared none —
   silence is not a claim, and the guess stayed as visible a guess as it was.
2. ~~**The overlay's "Decode limit" button**~~ lifted the budget entirely, so
   4K120 could be tested from a sideload rather than a rebuild. Deliberately not
   sticky: it lived for the life of the process, because the failure it could
   produce is a blank screen and nobody should meet that on a launch they did
   not ask for. Both are gone now — nothing enforces a ceiling, so there is
   nothing left to lift.
3. **`MF_MT_FRAME_RATE` was hard-coded to 60/1** on the input type, commented as
   nominal because it "only helps the decoder size its internal pool". Sizing the
   pool is not nothing — a hardware MFT picks its surfaces and its internal path
   from what it is told — so a decoder handed 60 and then fed 120 is a live
   candidate for the blank screen that got blamed on the silicon. It now carries
   the negotiated rate. **This alone may be the whole bug.**

**What to report back from the console:** the `decoder` / `max rate` / `dxva` /
`verdict` block from the dashboard log, then a 4K120 attempt with the decode
limit off. `decoded 0` with `fed` climbing is the decoder eating frames and
producing nothing — the known signature from §4b.2.

### 12.2 Ion

**The palette in this section was replaced on 2026-09-10 — see §13.1 for the
current one** (pure black, Ion Yellow and Ion Blue). Everything below about
*technique* still holds; only the colours moved.

`Ion.xaml` is a `ResourceDictionary` merged by `App.xaml`. It originally carried
the Android `Theme.kt` palette unchanged — Void, Carbon, Edge, Ion cyan, Matrix
green, and the rule that nothing else may be green. Matrix green and that rule
survive; the ground and the accent do not. The type ramp is deliberately *not*
carried over from Compose: it sizes for a phone at 30 cm, this is read at three
metres — and it is now authored in the 4K design space (§13.2).

The one technique worth knowing: a UWP Button's hover/pressed/focus appearance
comes from its template's VisualStateManager, which reads **theme resources by
key**. Setting `Background` in a `Style` restyles the rest state and nothing
else, so the button turns grey again the moment it takes focus — which on a
console is most of the time. Overriding the keys themselves is what makes every
state consistent, and it does it **without replacing a single ControlTemplate**,
so the console's own focus behaviour — which gamepad navigation depends on
entirely — is left exactly as Microsoft shipped it.

`Ion.xaml` must be a `<Page>` in the vcxproj, not `<None>`. As `None` it is
packaged but never compiled, and the failure is a runtime "cannot find a
resource with the key" on first navigation rather than anything at build time.

### 12.2b The chord now carries both gestures, and View got its latency back

Menu+View: **tap toggles mouse mode, hold (700 ms) opens the overlay.** The
View-hold gesture is gone.

That is better than consistency alone, and the reason is worth keeping. The old
arrangement had to **withhold every single View press for 700 ms** in case it
turned into a hold — so an ordinary Back/View press reaching the game was always
a third of a second late, on a button plenty of games bind. Only the chord pays
that delay now, and a chord pressed together is never meant for the game anyway.

Two rules inside it:

- **Nothing happens on the press edge.** Same delay-rather-than-retract rule the
  old View trap followed: the first moment of a hold is indistinguishable from a
  quick press, and retraction cannot work, because by the time we know we have
  already toggled the mode and un-toggling it is a second visible event the user
  did not ask for.
- **`chordFired` makes the two exclusive.** Without it, holding the chord opens
  the overlay at 700 ms and *also* toggles mouse mode on release — so every
  overlay summon would leave the controller driving a cursor nobody asked for.

The whole chord is still swallowed either way, which is still what keeps
`gamepad_mouse.rs` out of the picture (§6.3).

### 12.2c 4K120 is LIVE — and the four bugs between here and there

**Live-confirmed 2026-09-09**: 3840x2160@120, 56 of 61 host samples at 120-121
fps, **4 invalidations and 6 IDRs for the whole session**, worst frame age 92 ms.
The comparable session two builds earlier had **822 invalidations**.

Getting there took four fixes, and the order matters because each one hid the
next.

**1. The frame queue was sized in FRAMES, not TIME** (`echo-client/src/frames.rs`).
`CAPACITY = 3`, documented as "~50 ms of slack at 60 fps" — which is 25 ms at
120. The number was right and the unit was wrong, and it halved at exactly the
rate this client exists to reach. It is now `SLACK_MS = 50` sized against
`MAX_FPS`.

**The cascade this produced is the part worth remembering**, because none of it
looks like a queue problem from the sofa:

  1. the queue drops a frame locally
  2. `last_delivered` jumps, so the receiver reports **transit loss** — the
     client asks the host to invalidate frames that were never lost on the wire
  3. the drop re-arms the keyframe gate, so more frames are refused behind it
  4. at 4K the host's DPB is 5 frames, so a 4-5 frame invalidation range
     immediately exceeds it: `RFI range … >= DPB 5 — forcing IDR`, then
     `[LTR] no usable long-term reference`. **Both repair rungs are
     structurally unable to help at this resolution.**
  5. so every one costs a full 4K keyframe — 84 in 400 log lines, 20 Mbps of
     repair traffic, and a picture that visibly blinks

**2. `HdmiDisplayHdrOption::EotfSdr` does not work.** It reads like the obvious
way to say "drive this SDR" and the console answers `E_INVALIDARG` — **thrown,
not returned**, so it escaped through the outer catch, the mode was never set,
and the console sat at 1920x1080@60 with the swap chain sized to match. One
wrong enum cost the app 4K entirely, and it presented as a UWP container
restriction.

`moonlight-xbox` uses **`None` for SDR and `Eotf2084` for HDR, and nothing
else** (`State/MoonlightClient.cpp:137-150`). Checked against their source
rather than reasoned about. Each attempt now has its own try/catch, because
"returns false" and "throws" are both real answers and only one was handled — a
fallback that cannot run is not a fallback.

**3. The green bar was padding, not stride.** A decoder surface is allocated at
the ALIGNED size (1088 rows for 1080), and `BlitFrame` sized its video processor
from `srcDesc`, so eight rows of undefined memory were stretched onto the
screen. Fixed with `VideoProcessorSetStreamSourceRect` at the coded size, which
is free because the processor is already scaling.

**4. `extra_hw_frames`.** The D3D11VA pool is sized from the stream's DPB on the
assumption the caller returns every frame immediately; this decoder holds one
for the renderer. Missing, the decoder cannot obtain a surface and it presents
as missing references.

#### Two dead ends recorded so they are not re-run

- **A private NV12 copy in `TryGetFrame` was built, tested and removed.** The
  theory was that handing out the decoder's live pool surface aliased against
  its own reference pictures. It does not: `fed == decoded` with every decoder
  counter at zero was the frame queue all along. And the copy was actively
  harmful here — it runs on the present thread inside `m_lock`, which `Submit`
  also needs, so a per-frame 4K copy put the decode-context mutex and the shared
  D3D context in the feeder's way: `dropped overflow` 308 and worst frame age
  483 ms at 4K120, against 0 at 4K60.
- **Do not make the HDMI refresh rate a hard cap on the requested fps.** It was,
  briefly, and it immediately removed the operator's ability to test 120 at all
  when the output read 60 Hz. One reading from one API is too thin a basis for
  overruling an explicit press. It warns now.

#### The diagnostic that ended it

`echo_stats` had been in the bridge since the start and this client never called
it. It already tracked `frames_dropped_overflow` — the exact counter that names
this fault — while several sessions went into adding decoder-side counters that
**structurally could not see it**, because a frame that never completes never
reaches the decoder. `fed == decoded` and "the picture is decaying" are entirely
consistent, and that is the trap.

**Before adding an instrument, check what the shared core already measures.**

### 12.3 The overlay already existed — what was missing was one control

Worth recording, because it is the third time on this project: the request was
to *build* an in-game overlay with disconnect, mouse-mode toggle and
diagnostics. **Disconnect and diagnostics were already there** (§6.4), along
with live resolution and frame-rate switching. What was genuinely missing was
the mouse-mode control, and the real complaint underneath it — that the chord
toggles **silently**.

(That "Disconnect" button is now **"Leave the stream"** and it *detaches* rather
than ending the session — §13.5. The toast below has been generalised into
`ShowToast` and is used for refusals on the dashboard too.)

Two additions:

- **`MouseModeButton`**, because a chord is not discoverable and a user who hits
  Menu+View by accident had no way back that did not require knowing what they
  had pressed.
- **A toast**, 1.8 s, bottom centre, `IsHitTestVisible="False"`. It appears over
  a live stream while input is being forwarded, so it must never take focus, eat
  a button, or move where the gamepad is pointing.

**The button does not write the flag.** `InputBridge::RequestMouseMode` posts an
atomic request that `PadLoop` consumes, and the loop performs the transition
through the identical path the chord takes. That indirection is load-bearing: a
transition is four things, not a bool — the flag, a zeroed snapshot on **both**
edges (a pad that merely goes quiet leaves the host holding Menu, and games read
Menu as pause), lifting whatever the triggers were holding on the way out, and
clearing the sub-pixel accumulator. A UI thread that set the atomic directly
would skip three of the four, and the resulting bug — a click that outlives the
mode that made it — would present as a host-side input fault a long way from
here.

The request is consumed **before** the forwarding gate, because the overlay is
open (and forwarding therefore parked) at exactly the moment the button is
pressed.

Also fixed: `InputBridge.h`'s header comment still said mouse mode was
implemented host-side and that "this file must not implement it". That was true
of an earlier draft and had been backwards since 2026-09-07.

---
## 13. Phase 3 (2026-09-10) — the dashboard becomes gesture-driven

Four rounds of live testing, and the headline is not the styling: **the
dashboard has no Stream or Pair buttons any more.** A drives launching, Start
carries everything else, and the two arrive by completely different routes for a
reason that took three builds to find.

Read §13.3 before touching anything that reads a button on the dashboard.

### 13.1 True black, and where the blue was actually coming from

The palette is `#000000`, not the old `#050508`. That is a functional choice
before an aesthetic one: a Mini-LED or OLED panel switches a dimming zone **off**
only for a genuinely black pixel, and a near-black keeps every zone under the UI
lit at its floor — visible as a grey haze framing the video.

One cyan became two accents with a rule, because a single hue on black gives a
screen no depth:

| | |
|---|---|
| **Ion Yellow** `#FFF200` | WHERE YOU ARE / WHAT YOU CHOSE — focus, selection, the active mode |
| **Ion Blue** `#2B8CFF` | WHAT IS HAPPENING NOW — live state, telemetry, a value still moving |
| **Matrix green** | unchanged: THE NETWORK ANSWERED, and nothing else |

The yellow is a *true* yellow rather than the chartreuse that "neon yellow"
usually means, and that is the Matrix rule doing work: at three metres a
green-shifted yellow and Matrix green are the same colour.

**The pixels that were reported as blue-grey were not XAML's.** They came from
the SWAP CHAIN. `VideoRenderer`'s background clear still matched the old palette
(`RGB(5,5,8)` — and blue-dominant, B8 against R5), and the `SwapChainPanel` is
stretched across the whole window ABOVE the Page's fill, the Frame's, and every
theme brush. Whatever that clear paints **is** the app's background wherever the
chrome does not cover it. A "the background is not black" report is answered
there first and in XAML second.

The XAML side is now hardened too — `ApplicationPageBackgroundThemeBrush` and
three sibling page grounds overridden, plus an explicit black on the root
`Frame`, which sits between the CoreWindow and the Page and had been using the
theme's lifted near-black. That is defence in depth, not the fix.

### 13.2 The 4K design space

`ApplicationViewScaling::TrySetDisableLayoutScaling(true)` at launch asks the
console for native pixels instead of a 200%-scaled 1080p view. But the layout
does **not** trust the answer: `ChromeRoot` is a fixed 3840x2160 canvas whose
scale is **measured** from the view it actually got (`ApplyChromeScale`), so

- request honoured → view is 3840x2160 logical, scale 1.0, every number lands on
  the pixel it names;
- request refused (a PC, an older console, a policy change) → view is 1920x1080,
  scale 0.5, and the same layout renders at exactly the proportions it would
  have had anyway.

The bool that call returns says whether the request was *accepted*, which is a
different question from what the view ended up being. A layout built on the
first question is wrong, silently, in every case where they disagree.

**The type ramp is 1.6x the old 1080p-space numbers, not 2x.** At 2x the chrome
would be pixel-identical to before — still enormous — and at 1x it would be half
the physical size and unreadable from a sofa. 1.6x lands at about 80% of the old
physical size: denser, more on screen, still above the ten-foot floor (~24 px
measured in the 1080p space, which is 38 here).

`ChromeRoot` is `HorizontalAlignment="Left" VerticalAlignment="Top"` on purpose —
a fixed-size child is centred by default, and a 3840-wide child centred in a
1920-wide parent starts 960 px off the left of the screen. The leftover after
scaling is taken out by hand in `ApplyChromeScale`, because `RenderTransform`
does not move layout.

### 13.3 A COMES FROM THE PAD THREAD — read this one

**`GamepadA` is not yours to intercept from XAML.** A is the console's Accept
button; the framework runs its own state machine over it to invoke whatever has
focus, and on this hardware a page-level `PreviewKeyDown` **never saw it at
all** — not with focus on a host row, not with focus on the page, not with the
press marked handled and not with it left alone.

Three builds were spent on the wrong side of that boundary. What finally named
it was **which button still worked**: `GamepadMenu` arrived through the *same*
handler, behind the *same* arming condition, through the *same* intercept, every
single time. That ruled out the intercept, the condition and the focus rect
together — the only thing not shared was the key itself.

The fix is `InputBridge`'s existing 250 Hz `Windows.Gaming.Input` poll — the
same mechanism the Menu+View chord has always used. It predates XAML's focus
entirely and **no control can consume from it**, because no control is on it.
`SetSinks` gained an `accept` sink that fires on A's rising edge, and only while
forwarding is parked, so during a stream A belongs to the game untouched.

Three rules that are load-bearing:

1. **Nothing is suppressed.** XAML still gets its own copy of A and still
   invokes whatever has focus. That is what keeps menus working — on the bare
   dashboard there is nothing for A to activate (`IsItemClickEnabled="False"` on
   the host list), and the moment a panel is open the page ignores the sink and
   lets XAML press the focused button.
2. **`FocusInsideDrawer()` is the arbitration.** A on the host list toggles the
   drawer; A on a tab inside it launches that app. Same physical press, same
   thread — what it is pointing AT is the only thing that can tell them apart.
3. **The sink arrives on the PAD THREAD.** `OnPadAccept` hops to the dispatcher
   before touching a timer or a panel. Getting that wrong is silent, not a
   crash: `DispatcherTimer` off-thread throws inside a `noexcept` pad loop, and
   the visible result is a gesture that does nothing.

**Both gestures resolve on the PRESS, never the release.** An earlier build
queued the outcome on the down edge and executed it on the up edge, and neither
gesture ever fired — marking a `GamepadA` KeyDown handled is what stops its
KeyUp from being routed at all. Suppressing a press and then waiting for its
release asks for an event that the act of suppressing removed. A first press
arms a 400 ms timer; a second inside the window IS the double tap and fires
immediately.

**The Diagnostics screen counts both paths**: `A pad N :: A xaml N down / N up`.
`pad` climbing while `xaml` stays at **zero** is the expected reading and the
evidence for this whole design. If `pad` does not climb while A is pressed, the
pad thread is not running or forwarding is on. If `xaml` starts climbing, the
platform changed and §13.3 needs revisiting.

### 13.4 The gesture map, and the inline drawer

| gesture | unpaired host | paired host |
|---|---|---|
| **A** | amber `NOT PAIRED :: press Start` toast | toggle the app drawer |
| **A A** | same toast | launch Virtual Desktop (app 5) |
| **Start** | the menu: Stop Stream, Stream, Pair, Settings | same |
| **B** | unwinds the innermost panel; leaves the app from the bare dashboard | same |

**The drawer is inline, not a flyout.** It lives in its own `Auto` row of
`SetupRoot` directly under the host card, so the card's `*` row gives up exactly
the height the drawer takes and the layout genuinely moves. It animates its own
`Height` (160 ms, ease-out) between 0 and its natural size.

Four things about it are not obvious:

- **The natural height is measured through real layout** — set `Height` to Auto,
  force a pass, read `ActualHeight` — not by measuring the content by hand. Hand
  measurement gets the hint line's wrapping wrong, because that depends on the
  width the row actually gets.
- **A `Grid` does not clip its children.** Without the `RectangleGeometry` on
  `AppDrawer.Clip`, resized from `SizeChanged`, the card spills over the hint bar
  for the whole of a collapse.
- **`EnableDependentAnimation` is not optional.** `Height` is a layout property;
  without it the animation silently does nothing and the panel simply appears at
  its final size, which looks like the code was never called.
- **Focus deliberately STAYS on the host list when it opens.** That is what lets
  a second A close it. Down moves into the strip when the user wants it.

Virtual Desktop is deliberately **absent** from the strip: it is what a double
tap launches, and listing it would make the fast path look like one more equal
option. The strip is Steam / Xbox / RetroArch / Mirror, each with a description
that follows the focus rect — because "Mirror" and "Virtual Desktop" sound like
the same thing and behave completely differently, and somebody picking blind
gets it wrong about half the time.

The drawer only ever opens for a **paired** host, with a backstop inside
`ShowAppDrawer` itself: every entry in it launches something, launching needs a
fingerprint, so for an unpaired host it would be four buttons that all answer
with the same refusal.

### 13.5 Two-step teardown — `echo_detach` is new, and it is the whole feature

`echo_close` **sends the host a goodbye** (`stop_session`), which the host
answers by tearing the session down and handing back the display it was driving.
So before this, every way out of a stream was the destructive one.

New bridge entry point `echo_detach(handle)`: same teardown, minus the wait for
the session task to unwind, and **the `stop` watch channel is deliberately NOT
signalled**. Signalling asks the task to shut down gracefully, and a graceful
shutdown is what sends the goodbye — whether it won the race with the runtime
drop would decide whether the user's monitor came back, so the race is removed
rather than tuned. The host sees the client go quiet, takes
`detach_on_disconnect`, and **holds the virtual display for its detach grace
period** so a reconnect walks back into the same desktop.

| action | call | host result |
|---|---|---|
| overlay → **Leave the stream** | `echo_detach` | detaches, **holds** its display |
| Start → Stop Stream → **End Stream**, live | `echo_close` | tears down, releases |
| Start → Stop Stream → **End Stream**, detached | `echo_release` | tears down, releases |

`echo_release` needs no session at all — ending a session never did — which is
what makes the detached case work when there is no handle left to ask. The
config used for the stream is kept for exactly this.

Both block, so both run on a pool thread: `echo_close` can take a second and a
half waiting for the goodbye, and on the UI thread that is a frozen screen at
the moment somebody is watching for their monitor to come back. **A failed
release does not clear the held state** — the badge and the confirmation behind
Start are the only two things pointing at an outstanding session, and clearing
them would leave a monitor nobody can get back and no sign anything is wrong.

### 13.6 Pairing initiates from Start only, and ends at paired

Two deliberate reversals of earlier behaviour:

- **`BeginPairing` has exactly one caller**, the Start menu's Pair button. The
  double tap and the app strip no longer fall through to it. Pairing is not a
  fast action — it opens a session, puts a PIN on the television and asks
  somebody to walk to another room — and reaching that by mashing A is a worse
  failure than not reaching it at all.
- **Pairing no longer auto-launches a stream.** Setup and streaming are two
  decisions; running them together means a user who wanted to set the console up
  now owns a live session, a virtual display on the PC, and a teardown to
  perform before they can do anything else.

`closed` fires whether the handshake succeeded or not, so success is read back
from what pairing actually **left behind** (`SelectedHostPaired()`) rather than
assumed from having reached that point. The host list is *rebuilt* rather than
re-labelled — each row's badge is built from `LoadHostFingerprint` at
construction, so PAIRED only appears if the rows are made again.

One trap worth keeping in mind: the Start menu's Pair button is gated on
`CanPair()`, which needs a selected host, and selection follows the focus rect.
On a freshly-booted console nobody has touched there is no selection — so the
**only** entry point to pairing would open with its button greyed out, and a
disabled control cannot take focus on a gamepad. Visible, greyed, unreachable.
`ShowActionMenu` now selects the first host when none is selected.

### 13.7 The decode ceiling is DELETED

`g_maxDecodePixelRate`, `DecodableFps` and the overlay's "Decode limit" toggle
are gone — removed, not defaulted off.

520M px/s was drawn through one data point: ten blank 4K120 sessions. §12.1 has
since **explained** those — Media Foundation handed the app container a software
HEVC decoder, and a software decoder was never going to do 4K120. The number
described that decoder, not this console. FFmpeg/D3D11VA is the decoder now,
4K120 is live, and a ceiling whose only remaining function is to refuse the
thing the port was built to do is worse than no ceiling.

What survives is the **panel refresh rate, which advises and does not veto** —
asking for more frames than the TV can show is real waste and worth naming, and
still the user's call. The decode probe (§12.1) is untouched and still on the
Diagnostics screen: it was always the honest half of this, a measurement sitting
next to the guess that used to overrule it.

### 13.8 Four smaller things, each of which cost something

- **`FfmpegHevcDecoder` reported `private copy` long after the copy was gone.**
  The frame path hands the renderer the decoder's own surface, and
  `CreateTexture2D` / `CopyResource` / `CopySubresourceRegion` appear **nowhere**
  in `FfmpegHevcDecoder.cpp`, `HevcDecoder.cpp` or `VideoRenderer.cpp`. That
  string's entire job is to say which pipeline is on the console; a stale one
  answers wrongly with total confidence. It reads `zero-copy` now, and the
  comment above it names what makes the claim checkable.
- **`/utf-8` added to the vcxproj.** The sources are UTF-8 with no BOM, so MSVC
  was reading them in the system ANSI code page: a multi-byte character inside a
  *wide string literal* became two wrong characters, and an interpunct in a
  status line reached the television as mojibake. Comments were unaffected,
  which is why it survived — the damage only showed in text the user reads.
- **`HostList().Focus()` right after appending items does not work.** A ListView
  creates a row's visual lazily during layout; until then there is no
  `ListViewItem` to receive focus and `Focus()` returns false. The symptom was a
  dashboard where the D-pad highlighted nothing, and the tell was the
  workaround — opening the Start menu and backing out calls the *same* `Focus()`,
  a second later, and worked every time. `FocusHostList()` forces the layout
  pass, focuses the **container** rather than the list, and posts one retry at
  `Low` priority.
- **XAML-referenced handlers must be `public`.** The generated code is not a
  friend of the implementation class, so a handler in the private section is a
  C2248 raised from inside `MainPage.xaml.g.hpp`.

### 13.9 Still not verified on hardware

Everything in §13 was reasoned and compiled, not measured, except where a live
report is quoted:

- the 160 ms accordion feel, and whether Down out of a single-item ListView
  lands cleanly on the drawer's tabs;
- whether the field is now genuinely black. If it is not, the next suspect is
  the swap chain being created as an `_SRGB` format — zero survives that
  unchanged, so it would point somewhere else entirely;
- the mic passthrough slider in Settings is a **placeholder**. It is a real,
  focusable control with a remembered value that is sent nowhere; the panel says
  so in words. It is enabled rather than disabled on purpose — a disabled
  control cannot take focus, so on a console it is invisible to the only input
  device there is, and the point of putting it in early is to settle the layout
  and the navigation order before the audio path arrives.

## 14. HDR10, device loss, and the manifest line that was missing (2026-10-07)

### 14.1 `hevcPlayback` is what gives an app 4K + HDR10 display modes

**Symptom:** Moonlight streams 4K120 HDR10 from Nova on the same Series X and
TV; Echo's HDR request ended `no PQ mode enumerated at this refresh - asking on
the current mode anyway ... console refused ... [now SDR]`. Echo, Moonlight and
Kodi all search for the HDR twin the same way (same size, refresh within
0.00001 Hz, `IsSmpte2084Supported` flipped), so the search was not the
difference: **Echo was being offered a different mode list.**

**Cause, from Microsoft's "4K video playback for UWP apps on Xbox" page:** "4K
and HDR10 video playback is supported on the Xbox One S onwards ... All these
capabilities are enabled using the special `hevcPlayback` capability in the app
manifest", and enabling it "changes the way your application is treated by the
Xbox operating system" -- 3.25 GB of memory instead of 1.25 GB, and the app no
longer runs beside a game. moonlight-xbox declares
`<rescap:Capability Name="hevcPlayback" />`; Echo did not. Now it does
(manifest note 4). It is a restricted capability: fine for a Dev Mode sideload,
needs approval for a Store submission.

**Not yet confirmed on the console.** If the HDR line still ends `[now SDR]`,
it now prints every mode at the current size with its PQ flag -- that table is
the next piece of evidence.

### 14.2 A swap chain accepting PQ does NOT mean the output is HDR

`CheckColorSpaceSupport(G2084_P2020)` reports PRESENT support on an Xbox whose
HDMI output is SDR. Microsoft: HDR10-to-SDR tone mapping is "done in the media
pipeline", which a swap-chain renderer does not use -- so PQ sent to an SDR
output is shown untone-mapped: **an almost entirely white picture** (live
2026-10-07). The stream gate in `BeginStream` therefore asks three things:
the preference, `CanPresentPq()`, and `echo::ConsoleOutputIsHdr()`
(`DisplayInformation::GetAdvancedColorInfo().CurrentAdvancedColorKind()`, the
check Kodi's UWP build uses). UI thread only. Any one false asks for SDR and
says which.

### 14.3 The renderer is per APP RUN, so one device loss blanked every session

`StartRenderer` and `StartDecoder` run once at launch. The present loop exits
on `DXGI_ERROR_DEVICE_REMOVED`, and nothing rebuilt it: four sessions in a row
read `decoded 274 drawn 0 ... last error 0x887A0005`. Every `RenderFrame`
failure was also a bare `return false`. Now: `RenderFailure` stage + HRESULT
and `GetDeviceRemovedReason()` land in `FailureReport()` on the panel, and
`NeedsRebuild()` triggers `RebuildRenderer()` at the top of `BeginStream`.
**Do not re-run `StartRenderer` for this** -- it also creates `m_session`, which
the input bridge's sinks hold by raw pointer. The cause of the 2026-10-05
removal is unknown; the smaller pre-`hevcPlayback` memory budget is a suspect,
not a finding.

### 14.4 Grey blocks after a repair were the HOST

Not a client bug, recorded here because it looks like one: an LTR recovery left
unheld short-term references live in NVENC, so frames after the repair
predicted from pictures the client never decoded (FFmpeg substitutes mid-grey)
and the client, seeing no gap, never asked again. Fixed host-side in
`shim.cpp` `RetireReferencesNewerThanLtr`; live-confirmed on Android.

### 14.5 Result: `hevcPlayback` + Game mode were NOT enough; the request now waits for a live swap chain

Live 2026-10-07 on the `hevcPlayback` build, with Echo set to **Game** in Dev
Home: the console still refused PQ, and the stream gate correctly asked Nova
for SDR (no white picture). Both are kept -- they are prerequisites Moonlight
also has, not the whole answer.

The remaining structural difference is **timing**. moonlight-xbox calls
`SetDisplayHDR` from moonlight-common-c's `setHdrMode` callback
(`State/MoonlightClient.cpp:306/356`), mid-stream, with its 10-bit swap chain
presenting. Echo called `RequestHdrMode` at startup step 2b, before the
renderer existed. Now:

 - `VideoRenderer::PreferPq(true)` makes the no-picture background a live
   R10G10B10A2 surface declared G2084_P2020;
 - `RequestHdrWithLiveSwapChain` sets that, waits for 8 presents (<= 2 s), then
   makes the blocking request on a pool thread. Startup calls it as step 5,
   after `StartRenderer`; the Settings toggle uses it too;
 - `BeginStream` retries once (`RetryHdrThenStream`) when HDR is preferred and
   the output is not HDR, then builds the request;
 - the gate accepts EITHER signal -- AdvancedColorInfo or the HDMI read-back --
   because neither has been verified on this console;
 - every `hdr` line is tagged `[at startup | from the settings toggle | at
   stream start, swap chain presenting N frames as <colour space>]`.

Built, not yet tested. If it still refuses, the `modes at this size:` table on
the HDR line is the next evidence.

### 14.6 The mode list CHANGES: the PQ twin appeared right after the refusal

The first `modes at this size:` table (2026-10-07, Game, `hevcPlayback`,
swap chain presenting PQ):

```
[at startup, swap chain presenting 8 frames as BT.2020 PQ (HDR10)]
no PQ mode enumerated at this refresh - asking on the current mode anyway:
console refused 3840x2160 @ 119.88 Hz, 24 bpp, RGB limited [now SDR]
modes at this size:
3840x2160 @ 59.94 Hz, 24 bpp, RGB limited
3840x2160 @ 119.88 Hz, 24 bpp, RGB limited
3840x2160 @ 59.94 Hz, 30 bpp, BT709 (HDR10 capable)
3840x2160 @ 59.94 Hz, 30 bpp, BT2020 (PQ capable) (HDR10 capable)
3840x2160 @ 119.88 Hz, 30 bpp, BT2020 (PQ capable) (HDR10 capable)
3840x2160 @ 119.88 Hz, 30 bpp, BT709 (HDR10 capable)
```

The search and the table read the same API a moment apart, and the twin the
search exists to find -- `119.88 Hz, 30 bpp, BT2020 (PQ capable)` -- is in the
table but was not in the list the search saw. The "refused" was the
speculative ask on the SDR entry, which could never have worked. **The console
does offer 4K120 PQ to Echo; the first enumeration just does not show it.**

`RequestHdrMode` now takes a **second look**: after a speculative refusal it
fetches the list again (up to five times, 250 ms apart) and, if the twin is
there, asks for that, logging `second look after the refusal: the list now
offers ...`. `DescribeMode` also prints `(stereo)`, the one search criterion
the table did not show. Whether the refusal or time is what populates the list
is still unknown.

### 14.7 Correction to 14.6: the list was NOT changing — the search rejects the entry

On the second-look build the console printed `second look after the refusal:
still no PQ mode near this refresh` -- five fresh searches over a second --
directly above a table that still listed `3840x2160 @ 119.88 Hz, 30 bpp,
BT2020 (PQ capable) (HDR10 capable)`. The table is read microseconds after the
fifth search, so the list did not change; `findTwin` rejects an entry that
looks like an exact match.

`findTwin` checks only PQ flag, raw width/height, `StereoEnabled`, and refresh
within 0.5 Hz -- NOT bit depth, colour space or pixel encoding (a second
opinion suggested those; the code does not test them). Size, refresh and the
PQ flag print identically in the table, so by elimination the suspect is
`StereoEnabled` (the one predicate the old table did not show) or something
not visible by reading. Now:

 - `findLoose` (PQ flag + size + refresh to two decimals, stereo NOT excluded)
   runs whenever `findTwin` comes back empty, including on the first search,
   so the doomed speculative ask on the SDR entry is skipped if it hits;
 - every row of the table carries findTwin's verdict --
   `<- pq ok, size ok, stereo no, 119.880000 Hz (d 0.000000) ok => MATCH` --
   and a `searched for:` header with the current mode's exact values.

Built, untested. The verdict column will name the failing predicate.

### 14.8 THE CAUSE: `IsSmpte2084Supported` returns a non-canonical bool

The verdict table (2026-10-07) for the twin the search exists to find:

```
searched for: 3840x2160, 119.880120 Hz +/- 0.5, PQ ON, not stereo (current mode stereo no)
3840x2160 @ 119.88 Hz, 30 bpp, BT2020 (PQ capable) (HDR10 capable)
    <- pq NO, size ok, stereo no, 119.880120 Hz (d 0.000000) ok => rejected
```

Stereo `no` on every row, refresh delta exactly `0.000000`. The ONLY failing
predicate is the PQ flag -- on a row that prints "(PQ capable)". Both come from
`mode.IsSmpte2084Supported()` on the same object: the label from
`if (flag)` (nonzero test), the verdict from `flag == enable` (compare with
C++ `true`, i.e. byte 1). Both hold only if the OS writes a "true" whose byte
is not 1. MSVC compares bool bytes, so `== true` fails on it. That one fact
explains every HDR search Echo ever ran coming back empty -- and means the
0e5f2b5 claim that the Series X "reports IsSmpte2084Supported clear on its
119.88 Hz modes" was this same bug, not the console.

moonlight-xbox and Kodi never hit it: they compare two OS values
(`mode->IsSmpte2084Supported != current->IsSmpte2084Supported`, 0xNN vs 0),
never one against a literal.

**Fix:** `RawPqByte` reads the flag through the ABI
(`get_IsSmpte2084Supported`) into an `unsigned char`; `IsPq` is `raw != 0`.
Every read in VideoRenderer.cpp goes through it -- including
`RequestBestHdmiMode`'s `isPq != currentIsPq`, which the same bug had broken.
The verdict column prints `(raw 0xNN)`; anything but 00/01 confirms it.
**Never call `IsSmpte2084Supported()` directly, and never compare a WinRT
bool from the OS against a literal.**

Second-opinion theories ruled out by the same table: a stereo/EDID 120 Hz flag
(stereo is `no`; and moonlight's own predicate is `StereoEnabled == false`, not
a parity check), and 119.88 Hz floating-point drift (delta `0.000000`).

### 14.9 LIVE-CONFIRMED (2026-10-07): 4K120 HDR10 on Echo/Xbox

The `IsPq` build engaged HDR on the operator's Series X; the operator noticed
it because the app's own UI went slightly darker (SDR UI composited into an
HDR output -- expected, and a polish item, not a fault). The workarounds built
for disproved theories were then removed: the "second look" re-fetch loop
(up to 1 s of sleeps) and the `findLoose` fallback. Kept: `hevcPlayback`, the
live-swap-chain request timing, the stream-start retry, the
output-is-really-HDR gate, and the per-row verdict table (printed only when
HDR fails -- it is what found this).

## 15. Audio to the TV, an SDR dashboard, one repair per stall (2026-10-07, evening)

All live-confirmed by the operator the same evening.

### 15.1 Downstream game audio -- `GameAudio.{h,cpp}`

The operator's report was "the host keeps forcing Steam Streaming Speakers and
no sound reaches the TV". Half of it was the host's watchdog (`CLAUDE.md`);
the other half was here: **this client had no audio renderer at all**, so no
host routing could ever have reached the TV.

- **FFmpeg's Opus decoder, not the Windows MFT.** Nothing proved the console
  exposes the MFT to an app; FFmpeg was already packaged. `build-ffmpeg.ps1`
  now enables `opus` plus swresample (configure: `opus_decoder_deps`), so
  **`swresample-5.dll` ships at the package root** and `build-app.ps1` checks it.
- **Pull model on the device clock.** `EchoSession::RenderAudio` keeps three
  20 ms buffers queued in an XAudio2 source voice; each `OnBufferEnd` is one
  `echo_poll_audio` step. CONCEAL and SILENCE both render silence; the codes stay
  distinct in the counters.
- Diagnostics: `audio  playing ... :: N decoded, N silent, N decode errors`,
  then `arrived / lost / underran / depth` from the bridge. `OFF - ...` names
  the stage that failed to open.

### 15.2 HDR only while streaming

§14.9's darker UI was the dashboard (SDR) composited into a PQ output, because
HDR was requested at startup and held. Now: startup asks for SDR, the toggle
only records the preference, `BeginStream`'s retry path engages HDR, and
`RestoreSdrAfterStream` gives it back on leave, end, error or a refused connect
(`m_hdrEngagedForStream`). `LeaveStreamingUi` skips the restore when a NEWER
session is already open, so a late `closed` from a superseded session cannot
pull the console out of HDR under the next stream.

### 15.3 The start-of-stream burst was the shared frame queue

Every 4K120 session opened with `invalidated 2-2`, `3-3`, `4-4` and a 4K IDR
for each. The decoder stalls on the opening IDR, `FrameQueue` (50 ms) overflows,
and each overflow evicted ONE frame and stayed full. `echo-client`'s
`FrameQueue::push` now evicts the head and every frame that depended on it, up
to a queued keyframe, and reports one range. The host also drops a repair
range that an IDR already superseded. Sessions after the fix open with zero
invalidations.

---

## 16. The microphone (2026-10-07) -- LIVE-CONFIRMED on the console

The last direction. Headset -> `AudioGraph` -> libopus -> `echo_send_mic`. The
bridge and the host needed **no changes**: the uplink (`echo_send_mic` -> sealed
`mic_channel` datagrams -> `nova-server/src/mic.rs` -> VB-CABLE) was already
live for Android.

### 16.1 libopus, static, in the EXE -- not `echo_send_mic_pcm` in the bridge

§5 planned an `echo_send_mic_pcm` with the encoder in Rust. Not done, on
purpose: a C codec inside the `+crt-static` bridge is the cmake-vs-crt-static
fight `aws-lc-rs` already lost, while the exe is *already* a `/MD` Store-CRT
binary. So `xbox\build-opus.ps1` compiles libopus 1.5.2 with `cl.exe` under
`vcvarsall x64 uwp` into `xbox\EchoXbox\opus\opus.lib` (gitignored, like
`ffmpeg\`), and the exe links it. The bridge ABI is unchanged and stays the same
shape as Android's: one raw Opus packet per `echo_send_mic`.

- **No CMake on this box, and none needed** -- the script reads libopus's own
  `*_sources.mk`, so an upgrade picks up file-list changes by itself.
- **Acceptance check:** the lib's `/DEFAULTLIB` must say `MSVCRT`, never
  `LIBCMT`. Same rule as FFmpeg's dumpbin checks. Float build, plain C, no x86
  RTCD -- a 24 kbps mono voice frame is sub-millisecond on Zen 2.
- **Format is the host's**, identical to `MicCapture.kt`: 48 kHz mono, 20 ms,
  24 kbps, `OPUS_APPLICATION_VOIP`, no DTX.

### 16.2 `MicCapture.{h,cpp}`

`AudioGraph` (`GameChat`, `LowestLatency`) -> device input node -> frame output
node at the **graph's** format; each `QuantumStarted` downmixes to mono,
linear-resamples if the graph is not 48 kHz (never expected on a console),
applies gain, accumulates 960 samples and encodes on the graph thread.

- **The handle is a raw pointer** (`EchoHandle::from_raw` reads a magic word
  through it), so a send racing `echo_close` is a use-after-free. Every send is
  under `m_mutex`; `Stop()` zeroes the handle under it; `EchoSession::Close` and
  `Detach` zero `m_handle` under `m_micMutex` and call `StopMic()` **before**
  `echo_close`/`echo_detach`. Keep that order.
- **Opens at the grant** (`EnterStreamingUi`), not at connect -- before the grant
  there are no keys, and captured audio would queue into one stale burst.
- **Category: `Other` first, then `Communications`.** Communications is the chat
  category but can trigger system ducking of other audio -- the game audio this
  app plays. The diagnostics line names whichever answered. This is §5's open
  question (is the headset reachable while party chat holds it?) and the first
  hardware session answers it.
- **The slider is real now.** 0 = off and the headset is *released*; 50 = as
  captured; 100 = +6 dB, hard-clipped. Live mid-stream, persisted as
  `micLevel`. Default OFF: the first open raises a consent prompt.
- Diagnostics: `mic  capturing (Other, graph 48000 Hz x2, N-sample quantum) ...`
  then `sent / refused / encode errors / peak dBFS / gain`. **Peak near -120
  with `sent` climbing is a device delivering silence** (the VB-CABLE lesson),
  not a broken path. Host side: `Microphone ready` / `Microphone released` in
  `nova-service.log`.

## 17. Microsoft Store private submission (2026-10-11)

Reserved in Partner Center as **Echo Stream Client**. The manifest now carries
that identity, and `xbox/build-app.ps1` reads its certificate subject from the
manifest's `Publisher` instead of hard-coding it.

| Field | Value |
|---|---|
| `Identity/Name` | `Zeroorigin1985.com.EchoStreamClient` |
| `Identity/Publisher` | `CN=966F1B4F-E0AA-49A8-86CD-B67FF919632A` |
| `PublisherDisplayName` | `Zero@origin1985.com` |
| `DisplayName` (both) | `Echo Stream Client` |

These were re-typed from a truncated Partner Center copy. **If the upload is
refused for an identity mismatch, compare them with Product identity
character by character before suspecting anything else.**

- **A `Windows.Xbox` TargetDeviceFamily (min 19041, tested 22621) sits beside
  `Windows.Universal`, not in place of it.** The console reads the more
  specific entry; the dev box still installs the package.
- **No app-type extension in the manifest.** A
  `foundation:Extension Category="windows.appExtension"` block was proposed and
  **fails MakeAppx schema validation**: the root namespace allows only
  background/update-task categories there. Under `uap3` it packs, but
  `windows.xbox.application` is undocumented and changes nothing. On a retail
  console, App vs Game comes from the Partner Center category.
- **Store upload** (unsigned; Partner Center signs it):
  `MSBuild EchoXbox\EchoXbox.vcxproj /p:Configuration=Release /p:Platform=x64
  /p:UapAppxPackageBuildMode=StoreUpload /p:AppxBundle=Always
  /p:AppxBundlePlatforms=x64 /p:AppxPackageSigningEnabled=false` →
  `xbox\EchoXbox\AppPackages\EchoXbox\EchoXbox_<ver>_x64_bundle.msixupload`.
  **Each later submission needs a higher `Version`.**
- **The new identity is a new app on the console.** The old `Nova.EchoXbox`
  install keeps its own container, so the Store/new-sideload build starts
  with no pairing and no settings. **Re-pair it once.** The new sideload
  certificate (`CN=966F…632A`) must also be uploaded with the .msix, as before.
- **`hevcPlayback` justification** submitted in the certification notes:
  > This application is a low-latency, self-hosted game streaming client
  > designed for local network playback. The restricted hevcPlayback
  > capability is strictly required to access the console's hardware decoder
  > for HEVC (H.265) video streams at 4K resolution and 120Hz, and to process
  > SMPTE ST 2084 (PQ) colorimetry for HDR10 output. Without direct access to
  > this decoder, the application cannot render the 4K/HDR payload from the
  > local host server.

## 18. `hevcPlayback` removed after a 10.6.3 rejection (2026-10-15) — console test OWED

Certification rejected 0.1.0.0 under Policy 10.6.3 (restricted capability
without an adequate justification). The justification in §17 was also
**factually wrong**: the capability does not grant access to the hardware
decoder. Echo decodes with FFmpeg/D3D11VA, and it streamed 4K HEVC on
2026-09-07, before the capability existed. Microsoft has also said publicly
(Q&A, 2022) that 4K playback is "only supported for select managed partners",
so approval was never likely.

**Why removing it should be safe, and what is still unproven.** The capability
went in as the first theory for the HDR refusal (§14.1). §14.8 found the real
cause, and that same bool bug also explains the pre-capability symptom ("no PQ
mode at 120 Hz"). So the evidence that the capability was needed for HDR is
contaminated, but it has never been tested without it. **0.1.1.0 is that test.**

**Memory, estimated from the code (not yet measured):**

| Allocation | Size at 4K Main10 |
|---|---|
| FFmpeg D3D11VA pool: 1 + 16 (HEVC) + `extra_hw_frames` 8 = 25 × 3840×2176 P010 | ~600 MiB |
| `VideoRenderer` plane-copy texture (1 × P010) | ~24 MiB |
| Swap chain, 2 × 3840×2160 R10G10B10A2 | ~63 MiB |
| XAML/WinRT, FFmpeg + bridge DLLs, heap, frame buffers | ~100–200 MiB (guess) |
| **Total** | **~0.8–0.9 GB** |

It fits under 1.25 GB, but with only ~350 MB to spare, so "comfortably" is
not the right word. Microsoft's page accounts Series X|S graphics memory in a
separate "extended" partition. If D3D surfaces count there rather than against
the 1.25 GB, the headroom is much larger. Only the console can say which.
**The lever if it is tight:** `extra_hw_frames` 8 → 2 frees ~145 MiB. It was
raised to 8 while chasing decay that turned out to be the host's LTR bug
(§14.4). The +16 is FFmpeg's generic DPB allowance (Nova's 4K DPB is 5);
trimming it needs a custom `hw_frames_ctx`.

**New `memory` line on the diagnostics panel:** `app N MB peak N MB limit N MB
:: graphics …`. `MemoryManager::AppMemoryUsage/Limit`, plus the Xbox
`IApplicationResourcesStatics2::GetExtendedMemoryInfo` graphics partition from
Microsoft's 4K page. That interface is documented for apps WITH
`hevcPlayback`, so `graphics partition n/a` on 0.1.1.0 is expected, not a fault.
The `limit` should read ~1280 MB. If it reads ~3328, the capability is still
in the installed build.

**Test procedure (0.1.1.0 sideload):**
1. Uninstall the old build first: same identity, and a higher version installs
   over it, but a clean install proves the manifest.
2. Stream 4K120 HEVC HDR10 for 10+ min, including a busy scene.
3. Pass = the `hdr` line engages PQ (not `[now SDR]`), the picture is HDR, no
   `0x887A0005`, and `memory` peak stays well below limit.
4. If HDR fails: the per-row verdict table prints. Every row `pq NO` would
   mean the console now withholds PQ modes, so the capability IS load-bearing.
   That outcome needs a different conversation with certification, not a
   re-justification.

**Store:** `EchoXbox_0.1.1.0_x64_bundle.msixupload`, zero restricted
capabilities. Delete the §17 justification from the certification notes.

### 18.1 First console run of 0.1.1.0 (2026-10-15): SDR + periodic blocks, NOT yet attributable

Host evidence (`nova-service.log`, `nova.log`):
- **The Xbox asked for SDR in both sessions.** The start line had no `/HDR10`
  (`validate` grants HDR for every HEVC request), and the Worker encoded
  `is_hdr=0`, NV12. So the client's own stream gate decided the output was
  not HDR. The reason is on its diagnostics screen (`hdr` line + mode
  table); the client never writes its log to a file.
- **The blocks are client stalls, not network loss.** Session 2 had a
  `invalidated frames N-(N+5)` about every 100 frames during motion. That is
  always 6 frames, i.e. the full 50 ms FrameQueue at 120 fps being flushed on
  overflow, on a LAN-direct path at 1–2 MB/s. The decode/present path stalled
  ≥50 ms roughly once a second.
- **Confounder: the app type.** The log shows a fresh pairing, so this was a
  clean install, and a clean install resets the Dev Home app type to **App**.
  The 2026-10-07 HDR success ran as **Game**. Per Microsoft's resource page,
  Apps get a ~45% GPU share and 1 GB; Games get the full GPU and 5 GB. Either
  the missing capability or the App type could explain both symptoms.
  **Next run: set Echo to Game in Dev Home, keep 0.1.1.0, and photograph the
  diagnostics screen (`hdr`, `hdmi`, `memory` lines).**

### 18.2 Second run (2026-10-15): the capability IS what withholds HDR

Diagnostics screen, 0.1.1.0, running as **Game** (`memory ... limit 5120 MB`,
which is the Game budget, so the app-type confounder in 18.1 is ruled out):

```
3840x2160 @ 59.94 Hz, 24 bpp, RGB limited  <- pq NO (raw 0x00) ... => rejected
3840x2160 @ 119.88 Hz, 24 bpp, RGB limited <- pq NO (raw 0x00) ... ok => rejected
```

Those are the ONLY two modes offered at 4K. With `hevcPlayback` (14.6, same
console and TV) the list also had `30 bpp BT709` and `30 bpp BT2020 (PQ
capable)` at both 59.94 and 119.88 Hz. Without it, the console hides every
10-bit and PQ mode from the app. `raw 0x00` is a canonical false, so this is
not the 14.8 bool bug. It is platform policy, not the hardware: the same
console and TV do 4K120 HDR10 for moonlight-xbox, which declares the capability.

Other readings: `memory app 686 MB peak 686 MB` on an SDR stream (NV12
surfaces are half the size of P010, so HDR would add roughly 300 MB if the
pool is counted here). That is under the 1280 MB App budget either way.
`dropped overflow 252`, `worst 51 ms`: the 6-frame stalls from 18.1 persist
even as a Game with the full GPU, so they are a separate issue and not
explained by the app type or memory.

### 18.3 0.1.2.0: `hevcPlayback` restored; the hitch is a throughput sawtooth

`hevcPlayback` is back (Version 0.1.2.0, sideload zip + Store msixupload)
pending reconsideration with the 18.2 mode-list evidence.

**The 0.1.1.0 hitch was not the memory telemetry.** Host-side spacing of the
6-frame `invalidated frames` reports: ~100 FRAMES apart (70–108), and about
one in five landed in the same second as the previous one. A 1 s
DispatcherTimer cannot fire twice in a second, and the telemetry ran on the UI
thread, which neither the decode thread (`FeedFrames`) nor the present thread
(`PresentLoop`) waits on. The shape is a sawtooth: the client sustains
slightly under 120 fps, a 6-frame backlog builds over ~100 frames, the 50 ms
FrameQueue overflows (`worst 51 ms`) and is flushed. Telemetry still moved to
a thread-pool sampler (`StartMemorySampler`), so the UI tick only formats
atomics.

**Open: what costs that ~5% of throughput.** 0.1.0.0 felt smooth and ran HDR
(P010, more work than 0.1.1.0's NV12). The only client difference is the
capability, and no other client code changed. So `hevcPlayback` may also change
how the OS schedules the app, which Microsoft does not document. 0.1.2.0
tests this: if `dropped overflow` stays near 0 at 4K120, the capability is
load-bearing for frame pacing too, and that belongs in the reconsideration.
If it persists, look at the client's decode/present pacing instead (`dropped`
was 19% of decoded on 0.1.1.0).

## 19. 0.1.3.0: the console dimmed a stream it could not see input for (2026-10-28) — SHIPPED

**Symptom.** With keyboard/mouse reaching the PC via VirtualHere (or plugged
into the PC), the Xbox pad sits untouched. After a few minutes the console
dims Echo and raises its idle overlay until the pad is bumped.

**Cause.** The console judges presence from ITS OWN input only. Nothing in
Echo idles on a quiet pad. Audited: `VideoRenderer::IdleWait` is a 1 ms
present-loop wait, the pad keep-alive only paces what is sent to the host, and
`NoVideoPanel` shows only while `drawn == 0`. No DisplayRequest existed
anywhere in the client.

**Fix (`MainPage.cpp`).** `HoldDisplayAwake(bool)` owns a lazily built
`Windows::System::Display::DisplayRequest`. `EnterStreamingUi` takes it and
`LeaveStreamingUi` releases it, which covers every exit (detach, End Stream,
`error`, `closed`). `m_displayHeld` keeps this side's count at 0 or 1, because
`RequestRelease` on zero throws. `HookLifecycle` releases on `Suspending` and
re-takes on `Resuming` only if `m_streaming`. The destructor releases. It is
held during streams only, so the dashboard still dims like any app. The log
shows `display     held awake for the stream` / `released`.

**Test.** Stream with VirtualHere input, leave the pad alone well past the
console's dim timeout. Pass = no dim, no idle overlay. If the overlay still
appears, it is not governed by DisplayRequest, and that is the next question.

Packages: `dist\EchoXbox-sideload-EchoXbox_0.1.3.0_x64.zip`,
`AppPackages\EchoXbox\EchoXbox_0.1.3.0_x64_bundle.msixupload`
(`hevcPlayback` still declared, as in 0.1.2.0).

## 20. §18.3 timing hooks (2026-10-29, built into 0.1.3.0, NOT yet run on the console)

**The suspect.** When the D3D11 hardware decoder is busy, FFmpeg retries
`DecoderBeginFrame` on `E_PENDING` with `av_usleep(2000)`
(`libavcodec/dxva2.c`), and an MSVC build implements that as `Sleep(2)`
(`libavutil/time.c`). Nothing in this app raises the timer resolution (the
renderer deliberately avoids `timeBeginPeriod`), so each retry can sleep a full
~15.6 ms tick. Three of those is the 50 ms queue, which matches the 6-frame
overflows and `worst 51 ms`. Unproven until measured.

**What was added (diagnostics panel only, no behaviour change):**
`StageTimer.h` (lock-free histogram: `<2 / 2-8 / 8-14 / 14-20 / 20-35 / 35+`
ms, worst this second / this session). Decoder: `lock` (decode thread waiting
for `m_lock`), `submit` (`avcodec_send_packet` incl. the EAGAIN retry),
`receive` (TryGetFrame's drain). Renderer: `pull`, `draw`, `wait` (frame-latency
waitable), `present`. Renderer timers reset at each stream start.

**How to read it.** `submit` piling into 14-20 and 20-35 = the FFmpeg sleep;
fix = `timeBeginPeriod(1)` while streaming (check UWP availability), else
rebuild FFmpeg with a high-resolution wait. `lock` large = present thread
holding the decoder. `wait`/`present` large = compositor pacing. A smooth
`submit` tail under 8 ms = the sleep theory is wrong; look at the others.

## 21. Stream quality: resolution/fps presets + bitrate slider (2026-10-30, built into 0.1.3.0) — SHIPPED, 4K120 validated at ~84 Mbps

**Why.** Every Xbox session asked for a flat `kStreamBitrate = 40000`, so
4K120 ran at 39,488 Kbps (the encoder sat at its budget ~99% of gameplay)
while 1080p60 over-asked against an 18 Mbps ceiling. The host was never the
limit: `qos::resolution_ceiling` allows 84,090 Kbps at 4K120.

**What.** Echo Android's model, ported verbatim (`MainPage.cpp`
`BitrateForMode`): tiers 720p 10 / 1080p 18 / 1440p 30 / 4K 50 Mbps at 60 fps,
x(fps/60)^0.75, truncated to whole Mbps, clamped 10-100. Defaults:

| mode | 60 fps | 120 fps |
|---|---|---|
| 4K | 50 | 84 |
| 1440p | 30 | 50 |
| 1080p | 18 | 30 |
| 720p | 10 | 16 |

- **Settings → STREAM QUALITY**: resolution row (4K/1440p/1080p/720p), frame
  rate row (60/120), bitrate slider 10-100 Mbps (A engages, left/right 1 Mbps,
  B releases) with an AUTO / MANUAL readout. Saves for the NEXT stream only.
- **A mode change snaps the bitrate** (clears the override); the slider then
  overrides until the next mode change. Dragging back onto the recommendation
  counts as AUTO again.
- **Persisted** in LocalSettings: `streamWidth`/`streamHeight`/`streamFps`
  once the user picks a mode (until then the mode follows the TV, as before),
  and `bitrateKbps` only while overridden — so a future retune of the table
  reaches untouched installs with no schema migration.
- **The overlay's rows** write the same preference. A live overlay change
  still re-modes the host display, but the host's `SetDisplayMode` arm keeps
  the encoder fps and bitrate `start_session` negotiated — so the new bitrate
  (and a frame-rate change, at the encoder) land at the next stream. The log
  says so (`quality … take effect from the next stream`). Re-budgeting a live
  session would need fps+bitrate on `set_display` → IPC → Worker; not done.
- **echo-client `Event::Granted` now carries `bitrate_kbps`** (the host's
  settled video budget, already in the grant). The Xbox logs
  `granted     3840x2160 @ 120 fps, video budget 83488 Kbps (asked 84000)`.

**Test.** Fresh 0.1.3.0: Settings shows 4K / 120 / 84 Mbps AUTO on a 4K120 TV.
Start a stream; `nova-service.log` must read `🎚️ Video budget: 84000 Kbps
requested → 83488 Kbps, 512 Kbps reserved for audio`. Then pick 1080p60 (slider
snaps to 18), drag to 40 (MANUAL), restart the app: 1080p60 / 40 MANUAL
survives. Watch §18.3 (`dropped overflow`) at 84 Mbps — bigger frames are more
decode work per frame, and that queue was already the 4K120 weak point.

## 22. Microphone dies when the controller powers off; mic slider in the overlay (2026-11-08, 0.1.4.0) — SHIPPED

**Symptom.** Headset on the controller; pad turns off and back on mid-stream;
the mic stays dead until the stream is restarted.

**Cause.** `MicCapture` built ONE AudioGraph per stream. The headset leaving
raises `UnrecoverableErrorOccurred` (AudioDeviceLost) and a graph never
recovers from that; nothing listened, so the dead graph sat there until the
next stream built a new `MicCapture`.

**Fix (`MicCapture.cpp`).** The lost event drops the graph (on a pool
thread) and enters "waiting for a headset". A new graph is built on
`MediaDevice::DefaultAudioCaptureDeviceChanged` (role Default) and, as a
backstop, by a 3 s retry timer while no headset is present. "No microphone"
at the first open now waits too (pad off when the stream started);
AccessDenied stays OFF. Graph-thread state resets per graph. Diagnostics:
`mic` line reads `waiting for a headset - …` and counts `reopened N`.
Host unchanged: `mic.rs` idles on silence and restarts from the next packet.

**Test.** Stream with the mic on, switch the pad off ~10 s, back on. Pass =
voice reaches the PC within a few seconds of the pad reconnecting, and the
diagnostics `mic` line shows `reopened 1`.

**Overlay mic slider (same build).** The in-stream overlay (hold Menu+View)
gained a MICROPHONE slider beside CONTROLLER. It and Settings' `MicSlider`
share `OnMicLevelChanged` → `ApplyMicLevel`, which updates both labels,
moves the other slider (re-entry is a no-op), and only on a real change
saves `micLevel` and calls `EchoSession::SetMicLevel` -- so 0 releases the
headset and anything above reopens it, live.

**Version.** 0.1.3.0 is submitted to the Store; 0.1.4.0 is the working
version until the next submission. **The Store rejects any revision other
than 0** ("Apps are not allowed to have a Version with a revision number other
than zero", Partner Center 2026-11-09, against 0.1.3.1) — so a working version
bumps the THIRD field, never the fourth. Packages:
`dist\EchoXbox-sideload-EchoXbox_0.1.4.0_x64.zip`,
`AppPackages\EchoXbox\EchoXbox_0.1.4.0_x64_bundle.msixupload`.

## 23. Wake-on-LAN from an OFFLINE card (2026-11-09, 0.1.4.0) — SHIPPED

**What.** A sleeping or shut-down PC used to vanish from the host list —
nothing to press. Now every paired host in `hosts.json` that mDNS cannot see
is shown as an OFFLINE card (`DiscoveredHost::offline`, id `saved:<address>`),
and A (single or double tap), or Start → Stream, on it wakes the PC.

- **The MAC** comes from the host's `_echo._tcp` TXT `mac=` (host side in
  CLAUDE.md, 2026-11-09). `RefreshHostList` writes it beside the pairing on
  every sighting (`SaveHostMac`: paired hosts only, no write when unchanged);
  `SaveHostFingerprint` now updates entries in place so a re-pair keeps it.
  A host seen only before this build has no MAC yet: its card says
  `OFFLINE // no wake address yet` until it is seen awake once.
- **The packet** is `echo_wake(mac, last_ip)` → `echo_client::wol` (shared
  with Android): 6xFF + 16xMAC to 255.255.255.255 and the /24 subnet
  broadcast, UDP 9 and 7, three bursts 200 ms apart, on a pool thread.
- **Success is the host reappearing in mDNS**, never "sent". A 1 Hz timer
  counts down 60 s on the status line (not the card — rebuilding the list
  every second would drop the focus rect), re-sends at 20 s, and restarts the
  DNS-SD watcher every 15 s as a backstop (`Stop` keeps the list, so nothing
  moves). `OnWakeTargetAppeared` toasts `<NAME> IS AWAKE`; the selection is
  carried from the `saved:` card to the live one by address.
- **A stale ONLINE card** (PC asleep, mDNS record still cached): a stream that
  errors before any grant sends a wake packet to the host's known MAC and
  toasts `NO ANSWER :: sent a wake packet - try again in ~30 s`.

**Limits, said on screen when it times out:** the BIOS/UEFI wake setting must
be on, and the PC must be wired (most Wi-Fi cards cannot wake a PC). The
console and the PC must share the LAN segment — a broadcast does not cross a
router.

**Test.** Sleep the PC (then, separately, shut it down). Card turns OFFLINE //
PRESS A TO WAKE. Press A: amber WAKING..., countdown on the status line, PC
wakes, card turns ONLINE with `IS AWAKE` toast. Diagnostics log shows
`wake        6 magic packets for 30:56:0F:44:51:E5 ...`.

## 24. 0.1.6.0: present loop, pacing toggle, licences (2026-12-10, branch `release/0.1.6.0`) — built, console test OWED

- **Compositor wait moved to the top of `PresentLoop`**, before the newest
  frame is pulled and outside `m_lock`. A local `slotHeld` pairs one waitable
  wait with one successful present; without it every idle pass would block
  the full 100 ms cap for a slot that never comes back.
- **The decoder wakes the present loop** (`FrameSignal`, VideoDecoder.h). The
  feed thread raises an auto-reset event after each successful Submit;
  `WaitForFrame` sleeps on it (16 ms safety cap) instead of the 1 ms
  `IdleWait` poll. Only decoders with `OutputReadyAfterSubmit()` signal
  (FFmpeg: yes; the MF fallback keeps polling). The event is cleared BEFORE
  each pull, never after. Shared ownership so a renderer rebuilt after device
  loss is never signalled through a dangling pointer. Diagnostics log line:
  `present     woken by the decoder on each frame`.
- **Settings → FRAME PACING**: Immediate (default, SyncInterval 0 + tearing,
  unchanged behaviour) or Smooth (SyncInterval 1: with MaximumFrameLatency 1
  the waitable opens once per refresh and the newest decoded frame is shown —
  Moonlight's display-locked mode). LocalSettings `smoothPacing`, absent =
  off, applied live. Diagnostics: `sync 1 (smooth)` / `sync 0 (immediate)`.
- **Colour-conversion shader is full fp32** (`min16float` was fp16 on RDNA2;
  10-bit PQ dark gradients rounded). Constant-buffer layout verified identical.
- **Settings → ABOUT → About and licenses**: version from the package plus the
  texts in `Assets\Licenses` (FFmpeg 7.1 notice + LGPL-2.1, libopus 1.5.2
  notice + BSD-3 and patent notice, and `Rust-crates.txt`: the 179 third-party
  crates linked into echo_xbox.dll with their own licence texts), read from the
  package at runtime and shown as a stack of short TextBlocks (the Rust file is
  ~210 KB). B returns to Settings. **`Rust-crates.txt` is generated:** re-run
  `python xbox/gen-rust-notices.py` whenever Cargo.lock changes. It walks
  echo-xbox's non-build, non-dev dependency graph for x86_64-pc-windows-msvc
  and uses dual-licensed "MIT OR Apache-2.0" crates under MIT.
- **Version 0.1.6.0** (0.1.4.0 and 0.1.5.0 were already used).

**Test.** Diagnostics shows the `present woken by the decoder` line and
`sync 0 (immediate)`; the §20 `wait` stage keeps its meaning. Toggle Smooth
mid-stream: `sync 1 (smooth)`, even motion on a pan. Open About and licenses,
scroll all three texts with the pad (Rust libraries is the long one), B back
to Settings.
