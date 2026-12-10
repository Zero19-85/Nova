# Nova — Native Rust GameStream Host

A zero-copy, native Rust + C++ NVENC game-streaming host that speaks the Moonlight/GameStream protocol. Goal: replace Sunshine with a portable, minimal single executable.

---

## Current State — production (Session-Survival Architecture, Phase 17)

Nova is in daily production use, serving **Moonlight** on any platform and **Echo**, Nova's own client, on Xbox and Android. Next up is [Nova 2.0 Beta](#nova-20-beta--upcoming): multi-seat concurrent streaming.

| Client | Platform | Where to get it |
|---|---|---|
| **Echo Stream Client** | Xbox Series X\|S (UWP) | **Live on the Microsoft Store** — Store ID [`9NBGGQF3D377`](https://apps.microsoft.com/detail/9NBGGQF3D377) |
| Echo | Android | APK built from `android/` (sideload) |
| Moonlight | Any (Android, iOS, Windows, macOS, Linux, Xbox, …) | Unmodified — Nova speaks GameStream |

What shipped, in short:

- **4K 120 Hz HEVC Main10 / HDR10**, validated at up to **~84 Mbps continuous**, which is Nova's 4K120 bitrate ceiling.
- **Lock-screen streaming**: reboot the host, connect, see the Windows login screen, and type your PIN with the remote mouse and keyboard. This needs Nova split into two processes plus a third, short-lived one. See [Architecture](#architecture).
- **Sessions that outlive the client.** A client that drops keeps its display for ten minutes, and Echo hands a live stream between Wi-Fi and cellular without ending it.
- **Zero-config WAN for Echo.** Nova asks the router for its port mappings over UPnP, publishes the public endpoint, and the client picks LAN or WAN per connection. See [Streaming from anywhere](#streaming-from-anywhere--zero-config-wan).
- **Controller rumble, two-way audio, Wake-on-LAN**, plus the input and audio routing covered below.

| Layer | Status |
|---|---|
| Pairing (RSA/AES-ECB, PEM plaincert) | ✅ Xbox & Android confirmed |
| Per-client trust — TLS client-cert identity, per-device store | ✅ Working |
| Pairing PIN dialog across the process split (Master↔Worker relay) | ✅ Working |
| RTSP handshake (OPTIONS/DESCRIBE/SETUP×3/ANNOUNCE/PLAY) | ✅ Working |
| H.264 video (NVENC CBR, infinite GOP, intra-refresh) | ✅ Working |
| HEVC Main8 / Main10 | ✅ Shipped — 4K@120, validated to ~84 Mbps continuous |
| AV1 Main8 (SDR, low-overhead OBU) | ✅ Working (Pixel 9 Pro confirmed) |
| HDR10 (HEVC Main10, BT.2020 PQ, MDCV/CLL SEI, configurable SDR white level) | ✅ Shipped — Xbox (4K120) and Android |
| 120 Hz negotiation (CCD-committed refresh) | ✅ Working |
| Strict frame pacing (duplicate P-frames on a static desktop) | ✅ Working |
| RTP packetizer + Reed-Solomon FEC | ✅ Working |
| ENet control stream (IDR, ping, input, disconnect) | ✅ Working |
| Congestion control (loss-driven bitrate cut + ramp-back) | ✅ Working |
| Audio (WASAPI loopback → Opus → RTP, AES-128-CBC) | ✅ Working |
| Ghost audio sink + mid-session routing watchdog (follows an output you pick) | ✅ Working |
| Mouse (absolute + raw relative), keyboard, gamepad (ViGEmBus) | ✅ Working |
| **Controller rumble / force feedback** → Moonlight (`0x010b`) and Echo | ✅ Shipped |
| Duplicate input filtering: a controller button never also arrives as a keyboard key | ✅ Shipped (host-side, every client) |
| Cursor compositing (WGC native; manual blend on DDA incl. HDR) | ✅ Working |
| Universal Virtual Display Driver (all apps, headless) | ✅ Working |
| VDD boots dormant — physical monitors undisturbed | ✅ Working |
| Dynamic resolution (VDD follows client negotiation, IddCx/CCD-native) | ✅ Working |
| Dynamic monitor naming (renames VDD to client device) | ✅ Working |
| `/resume` after client quit-without-disconnect (zombie sessions) | ✅ Working |
| **Master/Worker split — network survives sign-out & session swap** | ✅ Working |
| Secure-desktop capture (UAC / Ctrl+Alt+Del / lock screen mid-stream) | ✅ Working (WGC↔DDA live swap) |
| **Lock-screen streaming — connect pre-login, see the PIN screen** | ✅ Working |
| **Remote PIN entry — SYSTEM input helper defeats the UIPI swallow** | ✅ Working |
| SYSTEM launcher service (`NovaService`) — no logon task needed | ✅ Working |
| **Detached sessions — a client that vanishes keeps its display for 10 min** | ✅ Working |
| Per-session bitrate budget (resolution/fps ceiling, audio reserve) | ✅ Working |
| Physical display-mode baseline — the monitor comes back as it was | ✅ Working |
| Emergency display restore (logoff/shutdown/crash paths) | ✅ Working |
| **Wake-on-LAN**: real NIC MAC published in both mDNS records and `/serverinfo`, NIC armed at start | ✅ Shipped |
| Monitor wake state: the VDD is never enabled on the sign-in screen, so the physical monitor wakes lit after boot | ✅ Shipped |
| Local stream recording (tray → Start Recording, MKV by remux, no re-encode) | ✅ Working |
| Tray bug reporter (zips logs + specs, opens a prefilled GitHub issue, uploads nothing) | ✅ Working |
| `nova.toml` runtime config (no recompile needed) | ✅ Working |
| Inno Setup installer (driver + service install, upgrade-safe) | ✅ Working |

---

## Echo — Nova's own client

Everything above is Nova serving **Moonlight**, and it still does. Echo is a
second, parallel path: Nova's own native client, built so the host can be
reached over the internet without port forwarding and so features Moonlight's
protocol has no room for can exist at all.

Echo runs over **one hole-punched UDP path**, with every datagram sealed under
per-session AES-128-GCM keys exchanged over TLS. It shares Nova's capture,
encoder and audio pipeline wholesale — Echo added framing, not media.

**Echo for Xbox is published as _Echo Stream Client_ on the Microsoft Store**
(Store ID [`9NBGGQF3D377`](https://apps.microsoft.com/detail/9NBGGQF3D377)).
It is a native UWP app: FFmpeg driving D3D11VA for 4K120 hardware decode, HDR10
engaged only while a stream runs, XAudio2 for game audio. Echo for Android is
built from `android/`. Moonlight clients keep working unchanged beside both.

| Capability | Status |
|---|---|
| NAT hole punching + relay signalling (no port forwarding) | ✅ Working |
| Per-session sealed media (AES-128-GCM, FEC over ciphertext) | ✅ Working |
| Android client — HEVC via MediaCodec onto a SurfaceView | ✅ Working |
| **Xbox client (UWP) — 4K120 HEVC Main10 / HDR10, game audio — on the Microsoft Store** | ✅ Shipped |
| GameStream PIN pairing from the client, RSA-2048 identity | ✅ Working |
| Mouse (relative + absolute) and keyboard, own unreliable channel | ✅ Working |
| **Microphone passthrough — the phone becomes the PC's mic** | ✅ Working |
| **Game audio downstream — host → client, Opus, jitter-buffered** | ✅ Working |
| **A/V sync engine — video delayed to meet audio's hardware floor** | ✅ Working |
| **Zero-config discovery — the phone finds the PC by itself (`_echo._tcp`)** | ✅ Working |
| Reconnect into a detached session — display and desktop still there | ✅ Working |
| Survives backgrounding, screen lock and Activity teardown | ✅ Working |
| LAN-direct path (skip the relay on the same subnet) | ✅ Working |
| Gamepad over Echo (physical controllers → ViGEmBus), **rumble back to the pad** — Xbox + Android | ✅ Shipped |
| Keyframeless loss repair (RFI → long-term reference → IDR, client acks) | ✅ Working |
| **Xbox microphone — Opus, controller headset, auto-reconnects after a pad power cycle; mic volume slider in the Menu + View overlay** (0.1.4.0+) | ✅ Shipped |
| Android HDR10 | ✅ Shipped |
| Xbox stream quality presets (4K/1440p/1080p/720p × 60/120) + bitrate slider (4K120 → 84 Mbps) | ✅ Shipped |
| **Wake-on-LAN** — wake a sleeping host from its offline card (Xbox + Android) | ✅ Shipped |
| Console stays awake for the whole stream, even when input arrives only via VirtualHere | ✅ Shipped |
| Duplicate input filtering — Xbox pad presses are no longer also sent as keyboard keys (0.1.5.0+) | ✅ Shipped |
| Seamless Wi-Fi ↔ cellular handover mid-stream | ✅ Working |

### Audio, both directions

Upstream (**phone mic → PC**) renders into VB-CABLE and appears in Windows as
"CABLE Output" — any application can select it. Downstream (**PC → phone**)
carries the same Opus the GameStream path encodes, sealed onto Echo's own
channel because an Echo client listens on nothing but its punched path.

The two are kept apart by construction: the microphone renders into VB-CABLE,
and the game-audio ghost sink resolver refuses to select it. Pointing both at
one cable would feed the game back to the remote user as their own microphone.

**Microphone setup — VB-CABLE.** Microphone passthrough is built on
[VB-Audio Virtual Cable](https://vb-audio.com/Cable/) by VB-Audio Software
(donationware — thank you, VB-Audio). Install it on the host PC; Echo's
microphone then appears in Windows as **"CABLE Output"**, ready for games,
Discord and anything else that takes a microphone. Leave the game-audio side
alone: Nova sends game audio through Steam Streaming Speakers (or NVIDIA
Virtual Audio) on purpose, for the reason above.

On the Xbox the headset plugs into the controller and the audio travels as
Opus. The microphone level (0 = off, 50 = as captured, 100 = +6 dB) is on the
Settings screen and, since 0.1.4.0, on the in-stream overlay (hold
Menu + View). The microphone reconnects on its own if the controller is
switched off and back on mid-stream.

### USB peripherals over the network — VirtualHere

Nova and Echo work well alongside [VirtualHere](https://www.virtualhere.com/),
which shares USB devices over the network. Use it to pass a keyboard, mouse,
wheel, flight stick or wireless dongle from the couch straight to the PC while
the stream runs; the devices appear to Windows as if they were plugged in
locally, independent of Echo's own input channel. Echo keeps the console
awake for the whole stream, so a session driven entirely by VirtualHere
devices with the Xbox pad left untouched does not dim.

- [VirtualHere USB Server](https://www.virtualhere.com/usb_server_software): runs on the machine the devices plug into
- [VirtualHere USB Client](https://www.virtualhere.com/usb_client_software): runs on the Nova host

VirtualHere is third-party software with its own licence. Today it sits beside
Nova and is not integrated. Native per-session integration is part of
[Nova 2.0 Beta](#nova-20-beta--upcoming).

### Waking the host

Nova publishes its LAN adapter's real MAC address in both mDNS records
(`_echo._tcp` and `_nvstream`) and in `/serverinfo`, and arms the NIC for magic
packets at every start (`⏰ Wake-on-LAN:` in `nova-service.log`). Echo saves the
MAC with the host card, so a sleeping PC shows as an **offline card**, and
selecting it sends the magic packet. Moonlight's own Wake-on-LAN works too: it
used to receive a placeholder MAC. Nova does not change your BIOS WoL setting
or Fast Startup, but it reports both.

When the PC boots, the virtual display stays off until someone signs in. A
headless layout left over from an interrupted stream therefore cannot leave the
physical monitor dark on the sign-in screen.

### A/V sync

Audio latency on the reference device measures **190 ms** — 40 ms track buffer,
20 ms decoder, ~70 ms device output stage, plus 60–80 ms of jitter buffer. Most
of that is a hardware floor: the fast mixer path is already granted and the
jitter depth is burst insurance that measurement showed was necessary.

Audio cannot be pulled forward, so **video is pushed back** to meet it. The
client holds each frame a measured interval past its arrival, tracking the audio
pipeline's own latency reading automatically.

**It is off by default**, because it buys sync with input latency — a delayed
frame is a delayed view of your own mouse. Right for watching something, wrong
for playing something. The toggle lives in the stream's control panel and says
so.

### Finding the host

The phone discovers the PC by itself. Nova advertises `_echo._tcp` over mDNS —
a **second** service record, never extra keys on the `_nvstream` one Moonlight
reads — carrying the host's name, its certificate fingerprint, and the relay URL
and pin when both are configured. Tapping a result fills the connection form in.

The fingerprint in that record is **a hint that pre-fills a field, and nothing
more**. mDNS is unauthenticated: anything on the LAN can advertise a service and
claim any fingerprint. Echo never adopts it as the host's identity — that is
written only by a completed PIN handshake — and uses it solely to label a
discovered host as one you have already paired with.

### Streaming from anywhere — zero-config WAN

Live-confirmed 2026-08-20: frames from the PC to a phone on Verizon 5G, with no
port forwarding configured by hand.

Echo picks its route per connection, in order, and stops at the first that works:

| Stage | Route | When it wins |
|---|---|---|
| 1 | **LAN direct** — candidate exchange over the host's TCP control port, then a UDP punch | phone and PC on the same network |
| 2 | **Relay + STUN hole punch** — candidates traded through the relay, media punched peer-to-peer | anywhere else, including cellular |
| 3 | **Direct WAN** — a manually configured endpoint, offered as an extra punch candidate | a host behind a port forward whose reflexive address is wrong |

Stage 2 is what makes remote streaming work, and the relay only ever carries
*signalling* — the two ends trade addresses through it and then send media
directly to each other. Your video never passes through a third-party server.

**Two things have to be true for stage 2 to work by itself:**

**1. UPnP must be enabled on your router.** At startup Nova asks the gateway for
its public address and for two port mappings — the relay's TCP port and the
media UDP port. Nothing else is opened; Echo's LAN control port is deliberately
never forwarded. The log says what happened:

```
🌐 UPnP: router found at 10.0.0.1:49153
🌐 UPnP: forwarded UDP 47998 + TCP 8443 to 10.0.0.205 — this host is reachable at <public IP>
```

`🌐 UPnP: no router answered` means UPnP is switched off on the gateway (it
often ships that way), or the router does not support it. Enable it in the
router's admin page and restart the service. Mappings carry a lease and are
renewed while Nova runs, so a Nova that stops running stops holding them open.

If your ISP puts you behind carrier-grade NAT, Nova detects it — an "external"
address in `100.64.0.0/10` cannot be forwarded to — and says so rather than
advertising an address nothing can reach.

**2. Pair on Wi-Fi first, then leave.** The public address reaches the app
through the mDNS record, and mDNS only works on the local network. So a phone
must see the host at least once on Wi-Fi to store the endpoint it will dial from
cellular later. In practice: pair at home, then it works from anywhere.

Changed your relay or public address? Open the app once on Wi-Fi to let the new
value propagate, or set it by hand with a long-press on the host card →
**Edit endpoints**.

**No UPnP, or you would rather forward the port yourself:** forward TCP 8443 and
UDP 47998 to the host, and set `advertise_url` (see
[Configuration](#configuration--novatoml)). Leave `url` on loopback — that is how
*Nova* reaches its own relay, and pointing it at your public address would make
the host depend on NAT hairpinning to talk to a relay on the same machine.

### Leaving and coming back

A client that goes quiet — backgrounded, screen locked, phone in a pocket, signal
lost — no longer ends its session. Encoding and transmission stop immediately, so
neither the GPU nor the uplink is spent on someone who is gone, while the virtual
display and everything running on it are **held** for ten minutes. Reconnecting
resumes into the same desktop rather than rebuilding it.

The wire distinction is *"said goodbye"* versus *"went quiet"*: a client that
deliberately stops sends `stop_session` first, and that still tears down in full.
Only a silent vanish detaches.

Details, and the bugs that shaped all of it, are in `HANDOFF_ECHO_AUDIO.md`,
`HANDOFF_ECHO_INPUT.md`, `HANDOFF_ECHO_P2P.md` and `HANDOFF_ECHO_ANDROID.md`.

---

## Architecture

Nova runs as **three cooperating processes**, each holding exactly the privileges its job requires. This is not incidental complexity — Windows makes it mandatory, and each boundary below exists because a single-process design provably cannot cross it:

- **WGC capture needs an interactive user.** `Windows.Graphics.Capture`'s broker fails with `0x80070424` under SYSTEM, so the capture/encode process must run as the logged-in user.
- **The Winlogon desktop admits only SYSTEM.** Capturing the lock/PIN screen needs a SYSTEM-derived token, which the user-session process cannot obtain for itself.
- **Injecting input into the credential provider needs a SYSTEM *primary* token.** UIPI judges the injecting process's primary token, not a thread's impersonation token — see [the UIPI trap](#the-uipi-silent-swallow).
- **Session 0 cannot inject input at all.** `SendInput` is session-local, so the service can never do it on the Worker's behalf.

```
Moonlight client
      │  HTTP  :47989 / HTTPS :47984  (pairing + app list, client-cert verified)
      │  RTSP  :48010                 (session negotiation)
      │  ENet  :47999 UDP             (control — IDR, ping, input)
      │  RTP   :47998 UDP             (video frames + FEC)
      │  RTP   :48000 UDP             (Opus audio)
      ▼
┌──────────────────────────────────────────────────────────────────────┐
│  MASTER — `nova-server --service`   (NovaService, SYSTEM, Session 0) │
│  Owns ALL networking, so client connections survive sign-out,        │
│  fast user switching, and Worker respawns.                           │
│    pairing.rs · rtsp.rs · control.rs · rtp.rs · session_negotiate.rs │
│    mDNS · RtpSender · audio TX · Worker supervision                  │
└───────────────┬──────────────────────────────────┬───────────────────┘
                │ \\.\pipe\NovaControl             │ \\.\pipe\NovaInput
                │ \\.\pipe\NovaMedia               │ (only while locked)
                ▼                                  ▼
┌───────────────────────────────────┐  ┌────────────────────────────────┐
│  WORKER — `--worker`              │  │  INPUT HELPER                  │
│  (elevated USER, console session) │  │  `--system-input-helper`       │
│                                   │  │  (SYSTEM primary token,        │
│  capture/  wgc.rs · dda.rs ·      │  │   console session)             │
│            desktop_switch.rs      │  │                                │
│  encoder.rs → shim → NVENC        │  │  Spawned only for a secure-    │
│  virtual_display.rs (VDD/CCD)     │  │  desktop interlude; injects    │
│  audio.rs (WASAPI → Opus)         │  │  mouse/keyboard into Winlogon, │
│  input.rs (mouse/kbd/gamepad)     │  │  then is killed on unlock.     │
│  tray.rs (icon + PIN dialog)      │  │  Gamepad stays on the Worker.  │
└───────────────────────────────────┘  └────────────────────────────────┘
      │
   Root\MttVDD   (Virtual Display Driver — IddCx, MttVDD 25.7.23)
   Boots dormant (devnode disabled). Activated per-stream.
```

**Why the split matters.** Before Phase 16, signing out killed the one process that owned both the network and the capture pipeline, so every client connection died with it. Now the Master holds the sockets and the client session while Workers come and go underneath it — at sign-out, session swap, or a crash. The Master replays the active session's `ConfigureStart` to each newly-connected Worker so streaming resumes without the client noticing.

**Capture backends.** WGC is primary (HDR-capable, DWM-composited cursor). When the input desktop switches to the secure desktop — a UAC prompt, Ctrl+Alt+Del, or the logon/lock screen — Nova swaps live to DXGI Desktop Duplication on a dedicated thread that impersonates the service-supplied SYSTEM token, then swaps back when the interactive desktop returns. A Worker started before login boots directly on DDA, and if no backend is available yet it retries in place every 3 s instead of exiting (which would crash-loop against the service's respawn backoff).

**Frame pacing.** WGC/DDA only deliver frames on desktop damage, so a motionless screen used to starve the client's decoder and let CBR degrade the picture until something moved. Nova now re-submits the last captured surface as a duplicate P-frame on every missed slot, giving Moonlight an uninterrupted constant-fps bitstream — the idle bitrate goes into refining the static image instead. NVENC still idles at 0% when no client is connected.

### The UIPI "silent swallow"

Worth documenting because it costs days to diagnose. With SYSTEM impersonation and a successful `SetThreadDesktop(Winlogon)`, the Worker's `SendInput` calls **return success** at the PIN screen and nothing appears in the password field.

The ACL checks impersonation satisfies (`OpenInputDesktop`, `SetThreadDesktop`, DXGI duplication) are kernel-object checks, which honour a thread's impersonation token. Injected input reaching the credential provider is gated separately by UIPI/integrity in `win32k`, which evaluates the **injecting process's primary token** — and the Worker's is the interactive user (High integrity), below Winlogon's System integrity. The call is accepted at the API boundary and the event is dropped before the UI sees it, so there is no error to log. The signature of this trap: **capture works, input silently doesn't.**

Sunshine sidesteps it by running its host as SYSTEM-in-session, which Nova cannot do (WGC breaks). Nova instead spawns a minimal `--system-input-helper` process with a SYSTEM primary token into the console session for the duration of the interlude, and the Master detours mouse/keyboard packets to it. Everything else — WGC, HDR, audio, gamepad — stays with the interactive Worker.

---

## Media Pipeline

### SDR — H.264 / HEVC Main8 / AV1 Main8
WGC BGRA8 → typed-RTV pixel shaders (BT.709 full→limited) → NV12 → NVENC

### HDR10 — HEVC Main10
WGC R16G16B16A16_Float (FP16 scRGB, VDD Advanced Color) → pixel shaders (scRGB→P010 BT.2020 PQ) → NVENC HEVC Main10 + HDR10 MDCV/CLL SEI

### AV1 notes
Confirmed working end-to-end (Moonlight Android, Pixel 9 Pro). Nova emits the low-overhead OBU bitstream Moonlight expects (`TD → SEQ_HDR → FRAME` on keyframes) — the NVIDIA SDK sample class's default IVF container wrapping is disabled, which was the root cause of AV1 being undecodable in earlier builds. Currently 8-bit SDR (Main8, `0x1000`); AV1 Main10/HDR is a planned follow-up. **NVENC AV1 encode requires an RTX 40-series (Ada) or newer GPU.**

---

## Virtual Display Driver — Headless Mode

Nova manages the [VirtualDrivers/Virtual-Display-Driver](https://github.com/VirtualDrivers/Virtual-Display-Driver) (`Root\MttVDD`) lifecycle entirely in-process via SetupAPI + the Windows CCD API (`SetDisplayConfig`). No HDMI dummy plug needed.

**Boot sequence:**
1. Pre-seeds all supported modes (720p/1080p/1440p/4K × 30/60/120Hz) into `vdd_settings.xml`
2. Enables HDRPlus in `vdd_settings.xml` (required for Advanced Color / FP16 mode)
3. Cycles the devnode once so the driver loads the full mode table, heals any stale headless topology left by an unclean shutdown, then hardware-disables the devnode (`DICS_DISABLE`) — invisible to DXGI/CCD/PnP until a client connects
4. Sweeps phantom monitor devnodes left behind by previous enable/disable cycles

**On stream start:**
1. `DICS_ENABLE` wakes the devnode; a CCD guard prevents it stealing primary on arrival
2. `SetDisplayConfig(SDC_TOPOLOGY_EXTEND)` adds the VDD as a secondary display
3. CCD source-mode write snaps the VDD to the client-negotiated resolution **and refresh** (IddCx ignores legacy `ChangeDisplaySettingsExW`; the target-mode index is invalidated so 120 Hz actually commits, and the committed value is read back and logged)
4. CCD topology write makes the VDD primary and deactivates physical display paths (true headless)
5. `SPDRP_FRIENDLYNAME` renames the VDD devnode to the connected device's paired name (e.g. "Xbox")
6. WGC rebinds to the VDD; the encoder is recreated at the negotiated resolution
7. The Worker launches the selected app **onto the virtual display** (the VDD is primary by this point, so windows can't open on the sleeping physical panel)
8. On stream end: full CCD topology restore, audio endpoint restore, devnode disabled again

**App routing.** Apps 2 (Steam Big Picture), 3 (Xbox app), 4 (RetroArch), and 5 (Virtual Desktop) all run headless on the virtual display. App 1 (Desktop) mirrors the physical primary. `nova.toml → headless_for_all_apps = true` (the default) keeps apps 2–4 headless; `false` restricts headless mode to App 5. **App 1 always mirrors the physical display, whatever the setting** — `app_launcher::uses_virtual_display` returns before it reads the flag — so a client that wants its own monitor must ask for App 5.

**Display safety net:** `impl Drop`, console-ctrl hooks, and a dedicated `WM_ENDSESSION` monitor window all funnel into one claim-once emergency restore — physical monitors come back even on logoff, OS shutdown, or a hard crash mid-stream. Boot-time healing covers the power-loss case.

---

## Download

Installers are published on the [GitHub Releases page](https://github.com/Zero19-85/Nova/releases).
Echo for Xbox is on the [Microsoft Store](https://apps.microsoft.com/detail/9NBGGQF3D377).

Free code signing provided by [SignPath.io](https://signpath.io), using a certificate by [SignPath Foundation](https://signpath.org).
See the [code signing policy](#code-signing-policy).

---

## Quick Start

```bash
git clone https://github.com/Zero19-85/Nova.git
cd Nova
cargo build --release
.\target\release\nova-server.exe --install-service
```

The service deployment is strongly recommended — it is what enables lock-screen streaming, secure-desktop capture, and session survival. A bare `.\nova-server.exe` still runs the legacy single-process host for quick local testing.

On first run Nova creates `nova.toml` in the exe directory. Edit it to change bitrate, codec, fps, and other settings without recompiling.

**CLI overrides** (all optional — `nova.toml` values used when omitted):
```
--codec h264|hevc|av1    Encoder codec
--bitrate N              Bitrate Kbps
--fps N                  Frame rate
--fec N                  FEC parity % (0 = disabled)
--width N / --height N   VDD boot resolution
```

**Service / deployment subcommands:**
```
--install-service        Register NovaService (SYSTEM launcher, auto-start)
--uninstall-service      Stop + remove the service
--install / --uninstall  Legacy scheduled-task deployment (fallback — no
                         secure-desktop or lock-screen capture)
```

**Internal modes** (spawned by the service, not for manual use): `--worker`, `--system-input-helper`, `--service`, `--system-token <n>`, `--system-fallback`, `--skip-vdd-cycle`.

---

## Configuration — `nova.toml`

Auto-generated on first run alongside `nova-server.exe`:

```toml
[stream]
width                = 1920    # VDD boot resolution (Moonlight overrides per-session)
height               = 1080
bitrate_kbps         = 15000
fps                  = 60
codec                = "h264"  # "h264" | "hevc" | "av1"
enable_hdr           = false   # force HDR10 even if VDD capability query is slow
headless_for_all_apps = true   # route apps 2-4 through the VDD (app 5 is always
                               # headless; app 1 always mirrors the physical monitor)
detach_grace_secs    = 600     # how long a vanished client's display is held
                               # (0 = indefinitely). End Stream ignores it.
allow_level6_dpb     = false   # 16-frame DPB at ≤1440p — only if EVERY client
                               # decodes HEVC level 6.0+

[audio]
endpoint_override = ""         # friendly-name substring or endpoint ID of the
                               # device to use as the ghost sink (empty = built-in
                               # list: Steam Streaming Speakers, NVIDIA Virtual Audio)

[network]
fec_percentage = 10            # Reed-Solomon parity % (0 = disabled). 10 covers
                               # the WiFi drops that leave smeared macroblocks an
                               # infinite GOP cannot repair until the intra-refresh
                               # sweep arrives; keyframes get double automatically.
                               # 5 is ample on a wired LAN. Do not go near 20 at
                               # high bitrates — the parity saturates the link.
audio_reserve_kbps = 512       # held back from video for the Opus pipelines
upnp = true                    # ask the router to forward the WAN ports at startup.
                               # Opens exactly two — the relay's TCP port and the
                               # media UDP port — never Echo's LAN control port.
                               # Leases are renewed while Nova runs.
wake_on_lan = true             # turn on Wake-on-LAN on the LAN adapter at startup.
                               # false leaves the adapter as it is; the MAC is
                               # still published for clients that wake it.

[echo]
enabled        = true          # Echo's mutual-TLS control port (LAN only)
port           = 48011
long_term_refs = false         # Echo only: LTR keyframeless repair (off — see config.rs)
still_keyframe = true          # one keyframe when the picture goes still
intra_refresh  = true          # rolling repair sweep on 4K Echo sessions

[echo.signaling]
url               = ""         # how THIS HOST reaches the relay. Loopback is right
                               # for a relay on the same machine.
relay_cert_sha256 = ""         # SHA-256 of the relay's TLS certificate
advertise_url     = ""         # how a REMOTE CLIENT reaches the relay, when that
                               # differs. Empty = worked out automatically (the
                               # UPnP address, else this host's LAN address). Set
                               # it if you forwarded a port by hand or your relay
                               # is behind a DNS name — and leave `url` alone.

[hdr]
max_luminance_nits = 1000      # match your TV: HDR600 / HDR1000 / HDR2000
max_cll_nits       = 1000
max_fall_nits      = 400
sdr_white_nits     = 280       # desktop brightness on an HDR client (80 + 4 × slider;
                               # 0 = leave Windows' setting alone)

[bugreport]
repository = "Zero19-85/Nova"  # where the tray's "Report an Issue…" files
output_dir = ""                # zip destination; empty = Desktop
```

---

## Installer

`nova.iss` at the project root is the production Inno Setup script. It bundles the VDD package and installs the driver using the installer's own admin token — no UAC child-process suppression, no internet download required at runtime.

**Build steps:**
```powershell
cargo build --release
# Copy pre-extracted VDD package to project root:
Copy-Item -Recurse "C:\VDD.Control.25.7.23" ".\VirtualDisplayDriver"
# Open nova.iss in Inno Setup Compiler and press Compile
# Output: Output\Nova_Alpha_Setup.exe
```

**What the installer does:**
1. Copies `nova-server.exe`, `nova_shim.dll`, `nova-relay.exe` + `install-relay.ps1`, `VirtualDisplayDriver\`, and the licence files (`LICENSE-MIT`, `LICENSE-APACHE`, `THIRD_PARTY_NOTICES.md`, `licenses\`) to `{app}`
2. Runs `nova-server.exe --install-vdd` — Nova creates the `Root\MttVDD` device and installs `MttVDD.inf` itself through SetupAPI, under the installer's elevated token (no `devcon.exe`; an upgrade updates the existing device instead of adding a second). The uninstaller runs `--uninstall-vdd`.
3. Runs `nova-server.exe --install-service` — registers **NovaService** (LocalSystem, auto-start) and removes any legacy scheduled task
4. Starts the service, which spawns the Worker into the current session
5. Registers the Echo signalling relay (`NovaEchoRelay`) and fills `[echo.signaling]` in `nova.toml` only where it is blank

**Network changes are disclosed and optional.** The installer's Tasks page lists the two system changes Nova makes on its own, both ticked by default: UPnP port forwarding on the router, and Wake-on-LAN on the PC's network adapter. Unticking either writes `upnp = false` or `wake_on_lan = false` to `nova.toml` (via `nova-server.exe --configure-network`) before the service first starts, so Nova never makes that change.

Upgrades stop the running service/host first so binaries are never locked mid-copy. An optional (opt-in) task can disable the UAC secure desktop for setups that prefer prompts on the normal desktop; the uninstaller restores the Windows default.

---

## Deployment Files

```
nova-server.exe      ← main binary (all modes; must be alongside nova_shim.dll)
nova_shim.dll        ← C++ NVENC/D3D11 shim
nova.toml            ← runtime config (auto-created on first run)
nova.log             ← Worker log   (capture/encode/VDD/audio)
nova-service.log     ← Master log   (networking, pairing, Worker supervision)
nova-input.log       ← input-helper log (secure-desktop injection only)
nova_paired.json     ← per-device trust store, keyed by client-cert SHA-256
VirtualDisplayDriver\← VDD package (bundled by installer)
```

---

## System Requirements

- **OS:** Windows 10 1803+ / Windows 11
- **GPU:** NVIDIA with NVENC — RTX series recommended for HEVC/HDR10; **RTX 40-series (Ada) or newer required for AV1 encode**
- **VDD:** Bundled in installer (`VDD.Control.25.7.23`) — no manual install needed
- **Gamepad passthrough:** [ViGEmBus](https://github.com/ViGEm/ViGEmBus) (optional — Nova offers to install it on first run)
- **Audio routing:** Steam Streaming Speakers or another virtual audio device (optional — falls back to host speakers)
- **Echo microphone passthrough:** [VB-Audio Virtual Cable](https://vb-audio.com/Cable/) (optional — only needed to use a client's microphone on the PC)
- **USB over the network:** [VirtualHere](https://www.virtualhere.com/) (optional, third-party — works alongside Nova and Echo)

---

## Known Limitations

- **H.264 at 4K@120fps** exceeds H.264 decoder Level 5.2 on some clients (e.g. Xbox) — use HEVC or AV1 at high resolutions/refresh rates.
- **AV1 is 8-bit SDR only** for now (Main8). HDR sessions negotiate HEVC Main10; AV1 Main10 is planned.
- **mDNS auto-discovery** may not work across WiFi APs with multicast isolation — add the host IP manually in Moonlight, or the host's address by hand in Echo.
- **Swapping networks (Wi-Fi ↔ 5G) while a session is *detached* can leave a black screen** until the stream is stopped and started again. A live stream hands over cleanly. The bug only hits a client that is away when the network changes: the session reconnects, but the picture does not always come back. Stop and reconnect is the workaround.
- **A phone must see the host on Wi-Fi once before it can stream over cellular.** The public endpoint travels in the mDNS record, and mDNS is local-only — so there is no way for a phone that has never been on the network to learn where to dial. Pair at home, then it works from anywhere.
- **Zero-config WAN needs UPnP enabled on the router**, and cannot work at all behind carrier-grade NAT. Nova detects both and says which; the fallback is a forwarded port plus `advertise_url`.
- **Cursor on the secure desktop** is blended manually on the DDA path (all shape types, SDR + HDR); minor visual differences vs. DWM compositing are possible during UAC/lock-screen interludes.
- **No virtual audio driver is bundled.** MTT's Virtual Audio Driver is code-signed but not Microsoft attestation-signed, so it cannot load under Secure Boot (device problem code 52), and Nova no longer ships it. Steam Streaming Speakers or NVIDIA Virtual Audio serve as the ghost sink instead; do not work around this by disabling Secure Boot.
- **Scheduled-task deployment** (`--install`) still works but cannot capture the secure desktop or lock screen, and does not get the Master/Worker split — the service deployment is required for those.
- **Echo's clients have no Opus packet-loss concealment.** Android's `MediaCodec` exposes no concealment entry point, and the Xbox renders a lost packet as silence too, so a lost audio packet is a 20 ms gap rather than an extrapolated one. Loss is reported separately from silence so the two are never confused. Software PLC is on the backlog.
- **Echo's A/V sync costs input latency** when enabled — it works by holding video back. Off by default; leave it off while playing.
- **Echo game audio requires a virtual sink** (Steam Streaming Speakers or NVIDIA Virtual Audio). Without one the host has no ghost sink to capture and the stream is silent. VB-CABLE is deliberately excluded from that list — it is the microphone's endpoint.

---

## Roadmap

| Phase | Description | State |
|---|---|---|
| 1–4 | Core pipeline (DXGI→NVENC→RTP, RTSP, pairing, audio, input) | ✅ Complete |
| 5 | VDD headless orchestration, dynamic resolution | ✅ Complete |
| 6 | HDR10 end-to-end (HEVC Main10, VDD Advanced Color, SEI) | ✅ Complete |
| 7–9 | Deployment, graceful shutdown, VDD boot isolation, perf, installer | ✅ Complete |
| 10–11 | VDD on-demand lifecycle, NVENC quality, congestion control, perf polish | ✅ Complete |
| 12 | IddCx CCD-native resolution switching | ✅ Complete |
| 13 | `/resume` zombie sessions, frameIndex fix, install elevation, boot healing | ✅ Complete |
| 14 | Per-client cert trust, phantom-monitor cleanup, emergency display restore, HDR/120Hz negotiation | ✅ Complete |
| 15 | Secure-desktop capture (WGC↔DDA), SYSTEM launcher service, audio single-owner, AV1 | ✅ Complete |
| **16** | **Master/Worker split, lock-screen streaming + remote PIN entry (SYSTEM input helper), strict frame pacing, universal VDD app routing** | ✅ **Alpha 2.0** |
| 17 | Sign-out stream recovery, detached sessions with hot reconnect, per-session bitrate budget, physical display-mode baseline | ✅ Complete |
| 17.x | Stream integrity (filler off, repair ladder, keyframe-storm gate), 4K120 HDR10 at ~84 Mbps, controller rumble, duplicate input filtering, Wake-on-LAN, boot monitor-wake fix, non-blocking logger, scheduling priority | ✅ Shipped |
| **2.0 Beta** | **Multi-seat concurrent streaming, per-session display/audio/input isolation, native VirtualHere integration** — see [below](#nova-20-beta--upcoming) | 🔜 Next |
| Later | AV1 Main10/HDR, attestation-signed audio driver | 🔜 Planned |

Echo's own track, numbered separately because it is a parallel product:

| Phase | Description | State |
|---|---|---|
| E1–E5 | Hole punching, relay signalling, sealed media, RUDP tunnel, keyframe gate | ✅ Complete |
| E6 | Android client — JNI bridge, MediaCodec decode, PIN pairing | ✅ Complete |
| E7 | Mouse + keyboard input, own unreliable channel; microphone passthrough | ✅ Complete |
| E8–E9 | Ghost-sink isolation, downstream game audio, A/V sync engine | ✅ Complete |
| E10 | Zero-config LAN discovery (`_echo._tcp`), detached-session reconnect, decoder lifecycle across backgrounding | ✅ Complete |
| E11 | LAN-direct path selection (staged LAN → relay → direct WAN cascade), UPnP zero-config WAN, Wi-Fi ↔ cellular handover | ✅ Complete |
| E12 | Gamepad over Echo, controller rumble (Xbox + Android), keyframeless loss repair with client acks | ✅ Complete |
| **E13** | **Xbox client: 4K120 HEVC / HDR10, game audio, Opus microphone with auto-reconnect + overlay slider, quality presets, Wake-on-LAN, duplicate input filtering — published to the Microsoft Store (`9NBGGQF3D377`)** | ✅ **Shipped** |
| E14 | Software Opus PLC on the clients | 🔜 Planned |

---

## Nova 2.0 Beta — Upcoming

Today one host runs one stream: a single capture/encode pipeline, a single
virtual display, a single Worker in the console session. Nova 2.0 removes that
limit. Several Echo clients will be able to stream **different Windows user
profiles from the same PC at the same time**, while the person at the physical
keyboard keeps working undisturbed.

**Multi-seat concurrent streaming.** Each Echo client signs into its own
independent Windows user session, kept in memory beside the console session,
and streams that isolated profile. The local physical display and the active
desktop are never taken over, re-arranged or locked. Architecturally this is
**N capture pipelines** (one Worker per seat, each bound to its own session)
and not a retargeting of the current one. The Master already owns every socket
and session record, and the Echo RPC already reports `DisplaySeat`s with
`multi_seat: false` as the hook for this.

**Per-session display, audio and input isolation.** Each seat gets its own
virtual display, its own audio endpoint (game audio out and microphone in), and
its own controller and HID input path. A seat's input lands only in its own
session, its audio is captured only from its own endpoint, and its display
lives only on its own desktop. No routing decision is shared between seats, and
nothing a seat does reaches the console session.

**Native VirtualHere USB-over-IP integration.** USB devices get attached and
routed per session, so a remote client, including an Xbox, gets isolated,
low-latency peripheral passthrough: a wheel, a flight stick or a wireless
dongle appears only in that client's session, with no input bleeding into
another seat or onto the local desktop. Today VirtualHere runs alongside Nova
as a separate tool ([see above](#usb-peripherals-over-the-network--virtualhere)).
Nova will support VirtualHere, not bundle it: VirtualHere will still be
obtained from, and licensed by, its publisher.

---

## License

Nova and Echo are licensed under either of

- MIT License ([LICENSE-MIT](LICENSE-MIT))
- Apache License, Version 2.0 ([LICENSE-APACHE](LICENSE-APACHE))

at your option. Copyright (c) 2026 Bobby "Zero" Spicer.

Unless you explicitly state otherwise, any contribution you intentionally
submit for inclusion in this project, as defined in the Apache-2.0 license,
is dual licensed as above, without any additional terms or conditions.

### Credits and third-party software

Nova stands on other people's work. The headless virtual monitor is the
[Virtual Display Driver](https://github.com/VirtualDrivers/Virtual-Display-Driver)
by MikeTheTech and contributors (MIT). NVENC encoding uses NVIDIA's Video Codec
SDK (MIT). Echo for Xbox decodes with [FFmpeg](https://ffmpeg.org) (LGPL-2.1) and
encodes the microphone with [Opus](https://opus-codec.org) (BSD). Hundreds of
open-source Rust crates do the rest. Every component, its licence and its
authors are listed in **[THIRD_PARTY_NOTICES.md](THIRD_PARTY_NOTICES.md)**.

Software that Nova *supports* but does not include (VirtualHere, ViGEmBus,
VB-Audio Virtual Cable, Steam Streaming Speakers) comes from its own publisher
under its own licence. Nova does not distribute or license it.

### Code signing policy

Free code signing provided by [SignPath.io](https://signpath.io), using a certificate by [SignPath Foundation](https://signpath.org).

- **Committers and reviewers:** [Bobby "Zero" Spicer (@Zero19-85)](https://github.com/Zero19-85)
- **Approvers:** [Bobby "Zero" Spicer (@Zero19-85)](https://github.com/Zero19-85)
- **Privacy policy:** [PRIVACY.md](PRIVACY.md). Nova and Echo collect no data. The network traffic they generate (STUN address lookups with Google and Cloudflare, the signalling relay on your own PC, UPnP requests to your router, mDNS on your local network) is listed there.

Only binaries built from this repository's source are signed, and every release is approved by hand before signing. Third-party binaries that ship with Nova, such as the Virtual Display Driver, keep their publishers' own signatures.

### Security and privacy

Nova's service runs as SYSTEM, so please report vulnerabilities privately; see
[SECURITY.md](SECURITY.md). Nova and Echo collect no data; see
[PRIVACY.md](PRIVACY.md).

NVIDIA, GeForce, GameStream and NVENC are trademarks of NVIDIA Corporation; Xbox
and Windows are trademarks of Microsoft. Nova is an independent project, not
affiliated with or endorsed by NVIDIA, Microsoft, VirtualHere or the Moonlight
project.
