use std::path::PathBuf;
use serde::Deserialize;

// ── Top-level ─────────────────────────────────────────────────────────────────

#[derive(Debug, Deserialize)]
#[serde(default)]
pub struct NovaConfig {
    pub stream:  StreamConfig,
    pub audio:   AudioConfig,
    pub network: NetworkConfig,
    pub hdr:     HdrConfig,
    pub echo:    EchoConfig,
    pub bugreport: BugReportConfig,
}

// ── Sub-tables ────────────────────────────────────────────────────────────────

#[derive(Debug, Deserialize)]
#[serde(default)]
pub struct StreamConfig {
    /// VDD boot width — overridden per-session by Moonlight negotiation.
    pub width:        i32,
    /// VDD boot height — overridden per-session by Moonlight negotiation.
    pub height:       i32,
    /// Default encoder bitrate (Kbps); client negotiation takes precedence.
    pub bitrate_kbps: i32,
    /// Default frame rate; client negotiation takes precedence.
    pub fps:          u32,
    /// Startup codec: "h264" | "hevc" | "av1"
    pub codec:        String,
    /// When true, Nova enables HDR10/HEVC-Main10 per-session even if
    /// VirtualDisplay::is_advanced_color_supported() returns false — useful
    /// when HDRPlus=true is set in vdd_settings.xml but the CCD query is slow
    /// to reflect the new capability after a devnode cycle.
    pub enable_hdr:            bool,
    /// Route the launching apps (Steam, Xbox, RetroArch, Virtual Desktop)
    /// through the Virtual Display Driver regardless of which app ID the
    /// client asked for. When false, the VDD is restricted to those same four
    /// by ID — which today is the same set, so the flag is close to inert.
    ///
    /// **App 1 (Desktop) is never affected either way**: it mirrors the
    /// physical primary, which is the whole point of that app. See
    /// [`crate::app_launcher::uses_virtual_display`] for why that exemption
    /// outranks this flag.
    ///
    /// Default true.
    pub headless_for_all_apps: bool,
    /// Seconds a **detached** session is held before Nova tears it down.
    ///
    /// A client that vanishes without saying goodbye (network drop, app
    /// backgrounded, phone in a pocket) does not end its session: the encoder
    /// stops and transmission stops, but the virtual monitor, the desktop
    /// arrangement and whatever is running on it are all left exactly as they
    /// were, so a reconnect inside this window resumes instantly instead of
    /// paying a full display cycle. When it expires, Nova tears down as if
    /// `/cancel` had been sent and the physical monitor comes back.
    ///
    /// 0 disables the timer — a detached session is then held until an explicit
    /// end or a restart.
    ///
    /// Not a timeout on the *stream*: an explicit "End Stream" (from the tray,
    /// the client, or `/cancel`) bypasses this entirely and tears down at once.
    pub detach_grace_secs: Option<u32>,

    /// Deprecated name for [`Self::detach_grace_secs`], still honoured so an
    /// existing `nova.toml` keeps working. Read only through
    /// [`Self::detach_grace`].
    pub idle_teardown_secs: Option<u32>,
    /// Allow a 16-frame DPB at 1440p and below, which requires the client to
    /// decode HEVC **level 6.0 or higher**.
    ///
    /// Off by default, and that default protects the ecosystem rather than
    /// the host. A deeper DPB lets reference-frame invalidation repair a
    /// larger burst with a P-frame instead of a keyframe, which is a real
    /// quality win -- but level 5.1 decoders (Apple TV, Raspberry Pi, budget
    /// Android) cap out at 12, and a stream asking for more is REFUSED by the
    /// decoder, not degraded by it. One over-eager host setting would present
    /// to those users as "Nova does not work", with nothing in the client to
    /// explain why.
    ///
    /// Nothing in either handshake reports a decoder level -- Moonlight never
    /// sends one, and Echo's SessionRequest carries no capability field -- so
    /// this cannot be negotiated today. Enable it only when you know every
    /// client that reaches this host is level 6.0 capable.
    pub allow_level6_dpb:     bool,
    /// NVENC preset, 1..=7 (P1 fastest .. P7 slowest). Always paired with the
    /// ultra-low-latency tuning, so no preset adds B-frames or lookahead;
    /// a higher one spends more encoder time per frame on motion search and
    /// mode decisions for the same bits. Read with [`Self::nvenc_preset`].
    pub nvenc_preset: u8,
    /// Adaptive quantisation: "off", "spatial", "temporal" or "both". Read
    /// with [`Self::nvenc_aq_mode`].
    pub nvenc_aq: String,
    /// Spatial AQ strength 1..=15; 0 lets the driver choose.
    pub nvenc_aq_strength: u8,
}

/// AQ bit for [`StreamConfig::nvenc_aq_mode`]; matches the shim's kAqSpatial.
pub const AQ_SPATIAL: i32 = 1;
/// AQ bit for [`StreamConfig::nvenc_aq_mode`]; matches the shim's kAqTemporal.
pub const AQ_TEMPORAL: i32 = 2;

/// Default for [`StreamConfig::detach_grace_secs`] — 10 minutes.
///
/// Long enough to cover the cases that motivated it (a phone that lost signal, a
/// laptop that slept, a client app backgrounded while its user does something
/// else) and short enough that a genuinely abandoned session returns the
/// operator's monitor within one coffee break.
pub const DEFAULT_DETACH_GRACE_SECS: u32 = 600;

impl StreamConfig {
    /// How long to hold a detached session, in seconds. 0 = hold indefinitely.
    ///
    /// Resolves the current name against the deprecated one: whichever the
    /// operator actually wrote wins, the new name wins if both are present, and
    /// an absent setting means [`DEFAULT_DETACH_GRACE_SECS`]. Distinguishing
    /// "absent" from "explicitly set to the default value" is the whole reason
    /// both fields are `Option` — an upgraded install that had tuned
    /// `idle_teardown_secs` must keep its tuning rather than silently adopting
    /// the new default.
    pub fn detach_grace(&self) -> u32 {
        self.detach_grace_secs
            .or(self.idle_teardown_secs)
            .unwrap_or(DEFAULT_DETACH_GRACE_SECS)
    }

    /// The configured NVENC preset, clamped to 1..=7.
    pub fn nvenc_preset(&self) -> i32 {
        i32::from(self.nvenc_preset.clamp(1, 7))
    }

    /// `nvenc_aq` as shim bits. An unrecognised value is treated as "off" and
    /// reported, rather than guessed at.
    pub fn nvenc_aq_mode(&self) -> i32 {
        match parse_aq(&self.nvenc_aq) {
            Some(bits) => bits,
            None => {
                println!("⚠️  nova.toml: nvenc_aq = \"{}\" is not one of off/spatial/temporal/both — AQ off",
                         self.nvenc_aq);
                0
            }
        }
    }
}

fn parse_aq(value: &str) -> Option<i32> {
    match value.trim().to_ascii_lowercase().as_str() {
        "" | "off" | "none" => Some(0),
        "spatial" => Some(AQ_SPATIAL),
        "temporal" => Some(AQ_TEMPORAL),
        "both" | "spatial+temporal" | "temporal+spatial" => Some(AQ_SPATIAL | AQ_TEMPORAL),
        _ => None,
    }
}

#[derive(Debug, Deserialize)]
#[serde(default)]
pub struct AudioConfig {
    /// Friendly name or GUID of the Windows audio render endpoint to use as
    /// the default during streaming. Empty string = Windows system default.
    /// Applied at session start in audio.rs (future work — logged for now).
    pub endpoint_override: String,
}

#[derive(Debug, Deserialize)]
#[serde(default)]
pub struct NetworkConfig {
    /// Reed-Solomon FEC parity shards as a percentage of data shards.
    /// 0 disables FEC entirely (useful for LAN-only installs with zero loss).
    ///
    /// This is pure overhead ON TOP of the negotiated video bitrate, so it is
    /// the cheapest headroom in the whole pipeline: at the 90 Mbps a 4K120
    /// session negotiates, 20% parity was adding ~20 Mbps and pushing the wire
    /// rate to ~111 Mbps — enough to saturate the link and starve the ENet
    /// control channel until it timed out (live 2026-08-07).
    ///
    /// **10% since 2026-08-20, and the arithmetic is why it is not a relapse.**
    /// The failure above was 20% of 90 Mbps = ~20 Mbps of parity on a link that
    /// could not carry it. A 1080p120 Echo session runs ~43 Mbps, where 10% is
    /// ~4 Mbps and lands at ~47 — nowhere near the earlier cliff. What it buys
    /// is the case the old comment already anticipated: on congested WiFi a
    /// dropped packet in a P-frame smears a region that an infinite GOP never
    /// repairs until the intra-refresh sweep reaches it, up to 2.5 s later at
    /// 120 fps. Live 2026-08-20, that showed as ghost mouse cursors trailing
    /// behind the real one, and it vanished when the bitrate was lowered.
    ///
    /// Still a per-link setting rather than a universal answer. On a wired LAN
    /// 5% remains ample and this is 5% of a bitrate spent on nothing; on a link
    /// bad enough that 10% does not cover it, lowering the bitrate is the
    /// better lever, because parity that does not fit is loss with extra steps.
    pub fec_percentage: u32,

    /// Bandwidth held back from the video encoder for the audio pipelines, in
    /// Kbps. Subtracted from the session's ceiling at negotiation, so video
    /// never budgets bandwidth that Opus is going to use anyway.
    ///
    /// The measured cost is ~140 Kbps: game audio is Opus at 128 Kbps
    /// (`audio.rs`) plus ~7% RTP/AES framing at 20 ms frames. The default is
    /// ~3.5x that, because the consequence of under-reserving (audio and video
    /// fighting at the moment the link saturates) is worse than the consequence
    /// of over-reserving by a few hundred Kbps. Echo's microphone travels the
    /// other direction and contends for the client's uplink, not the host's, so
    /// it is deliberately not counted here.
    ///
    /// Never claims more than a quarter of a session's ceiling — see
    /// `qos::MAX_RESERVE_FRACTION` — so raising this for a fat link cannot
    /// starve a thin one.
    pub audio_reserve_kbps: u32,

    /// Ask the router to forward Nova's WAN ports over UPnP.
    ///
    /// On by default, because the alternative is telling every user to log into
    /// their router — and a streaming host that only works on its own LAN is
    /// half a product. See `upnp.rs` for exactly which ports are opened (two)
    /// and which is deliberately never opened (48011, the LAN control port).
    ///
    /// Turn it off on a network where port forwarding is somebody else's
    /// decision — a corporate LAN, a shared house, a machine already reached
    /// through a VPN. Nothing else changes: LAN sessions are unaffected, and a
    /// relay that is reachable by other means still works.
    pub upnp: bool,

    /// Turn on Wake-on-LAN on the adapter that carries Nova's LAN address
    /// (`wol.rs`: `WakeOnMagicPacket` and `powercfg /deviceenablewake`).
    ///
    /// On by default, and an installer checkbox, because it changes the
    /// adapter's settings. Off leaves the adapter exactly as it is: Nova still
    /// publishes the MAC, so clients can still wake a PC armed by hand.
    pub wake_on_lan: bool,
}

#[derive(Debug, Deserialize)]
#[serde(default)]
pub struct HdrConfig {
    /// HEVC SEI type 137 (Mastering Display Colour Volume) — max panel luminance in nits.
    /// Standard HDR600 = 600, HDR1000 = 1000, HDR2000 = 2000. Default 1000.
    pub max_luminance_nits: u16,
    /// HEVC SEI type 144 (Content Light Level) MaxCLL — brightest single pixel across
    /// the entire stream, in nits. Tune to your content's measured peak. Default 1000.
    pub max_cll_nits: u16,
    /// HEVC SEI type 144 MaxFALL — maximum frame-average light level, in nits.
    /// Typically 100–400 nit for graded HDR content. Default 400.
    pub max_fall_nits: u16,
    /// Where SDR white lands inside an HDR stream, in nits — the virtual
    /// display's "SDR content brightness", applied by Nova whenever HDR engages
    /// on it. A desktop is SDR content, so this IS the desktop's brightness on
    /// an HDR client; real HDR game output carries its own nits and ignores it.
    ///
    /// Windows' slider is linear: 0 → 80 nits, 100 → 480, so `nits = 80 + 4 ×
    /// slider`. Default **280 = slider 50**, chosen by eye on a Pixel 9 Pro XL
    /// and the living-room TV (2026-10-09); the Windows default of 80 nits read
    /// as distinctly dark on both. `0` leaves whatever Windows has alone.
    /// Clamped to 80–480, the slider's own range.
    pub sdr_white_nits: u16,
}

/// The tray's "Report an issue…".
///
/// **There is no credential here and there is deliberately nowhere to put one.**
/// Nova zips the evidence, opens GitHub's issue form already written, and the
/// user attaches the zip and submits under their own account. Nothing is
/// uploaded by Nova.
///
/// An earlier draft had an intake-endpoint and a direct-token mode. Both were
/// removed rather than left switched off: an installer is not a secret store, so
/// a shipped token is readable by everyone who has a copy and revocable only for
/// all of them at once — and a config field for one is an invitation to put one
/// there. See `bugreport.rs`.
#[derive(Debug, Deserialize)]
#[serde(default)]
pub struct BugReportConfig {
    /// `owner/repo` the report is filed against. Only used to build the issue
    /// URL — not a credential, and it reveals nothing.
    pub repository: String,
    /// Where the finished `.zip` is written. Empty means the user's Desktop.
    ///
    /// The Desktop is the default because the next thing that happens is a drag
    /// into a browser, and it is the one folder every user can find mid-task.
    pub output_dir: String,
}

/// Echo side-channel (`echo_rpc.rs`) — the control/telemetry RPC for Nova's
/// native client. Absent from an existing `nova.toml` is fine: the whole table
/// is `#[serde(default)]`, so upgrading an install picks up the defaults below
/// without any config migration.
#[derive(Debug, Deserialize)]
#[serde(default)]
pub struct EchoConfig {
    /// Run the Echo RPC listener at all.
    pub enabled: bool,
    /// TCP port for the newline-delimited JSON control channel (mutual TLS).
    pub port: u16,
    /// WAN signaling relay — see [`SignalingConfig`]. Absent = LAN only.
    pub signaling: SignalingConfig,
    /// Long-term references (Tier 1 LTR) on Echo sessions. Off by default
    /// since 2026-10-28: an Xbox session showed minutes-old pictures in wrong
    /// colours with no loss and no decode error, and the LTR re-mark every
    /// 60 frames carried the damage forward until a keyframe cleared it.
    /// Moonlight sessions are unaffected by this flag.
    pub long_term_refs: bool,
    /// Send one keyframe when an Echo picture goes still, so a client whose
    /// references drifted silently is reset where it cannot be seen. On by
    /// default since 2026-10-29, once LTR-off had run alone with no blotches.
    pub still_keyframe: bool,
    /// The rolling intra-refresh sweep on shallow-DPB (4K) Echo sessions.
    pub intra_refresh: bool,
}

/// Signaling relay used for zero-config WAN connections (`echo::signaling`).
///
/// Entirely opt-in: with no `url` Nova never contacts anything, and Echo works
/// on the LAN exactly as before.
#[derive(Debug, Deserialize)]
#[serde(default)]
pub struct SignalingConfig {
    /// `https://` URL of the signaling relay. Empty disables WAN signaling.
    /// Plaintext is refused — the connection carries Nova's identity
    /// certificate.
    pub url: String,
    /// SHA-256 (64 hex chars) of the relay's TLS certificate.
    ///
    /// Required whenever `url` is set: the relay is authenticated by pin, not
    /// by a public CA, so trust is one key we operate rather than every CA on
    /// the internet. Rotating the relay's certificate means shipping a new
    /// pin.
    pub relay_cert_sha256: String,
    /// How long the relay may hold a long-poll open. Clamped to 5–55 s —
    /// middleboxes commonly cut idle HTTP requests around 60 s.
    pub poll_timeout_secs: u32,

    /// The relay URL to **advertise to clients**, when it differs from the one
    /// Nova itself dials.
    ///
    /// These are genuinely two different questions and conflating them breaks
    /// one of them. `url` is how *this host* reaches the relay, and for a
    /// self-hosted relay the right answer is `https://127.0.0.1:8443/…`:
    /// loopback, always up, no NAT involved. This is how *a phone on cellular*
    /// reaches it, which has to be a public address.
    ///
    /// Setting `url` to the public address to solve the second problem creates
    /// a new one — the host would then dial its own public IP and need NAT
    /// hairpinning to talk to a relay running on the same machine.
    ///
    /// Leave empty and Nova works it out: UPnP's mapped address if the router
    /// gave one, otherwise this host's LAN address. Set it when you have
    /// forwarded a port by hand, or when your relay is behind a DNS name you
    /// maintain. An explicit value here always wins — an operator who typed an
    /// address means it.
    pub advertise_url: String,
}

// ── Defaults ──────────────────────────────────────────────────────────────────

impl Default for NovaConfig {
    fn default() -> Self {
        Self {
            stream:  StreamConfig::default(),
            audio:   AudioConfig::default(),
            network: NetworkConfig::default(),
            hdr:     HdrConfig::default(),
            echo:    EchoConfig::default(),
            bugreport: BugReportConfig::default(),
        }
    }
}

impl Default for BugReportConfig {
    fn default() -> Self {
        Self {
            repository: crate::bugreport::DEFAULT_REPOSITORY.into(),
            // Empty = the user's Desktop, resolved at report time. Not resolved
            // here: a Worker respawned under the SYSTEM fallback has no user
            // profile, and a path baked in at startup would point at whichever
            // identity happened to be running then.
            output_dir: String::new(),
        }
    }
}

impl Default for EchoConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            port: 48011,
            signaling: SignalingConfig::default(),
            long_term_refs: false,
            still_keyframe: true,
            intra_refresh: true,
        }
    }
}

impl Default for SignalingConfig {
    fn default() -> Self {
        Self {
            url: String::new(),
            relay_cert_sha256: String::new(),
            poll_timeout_secs: 30,
            advertise_url: String::new(),
        }
    }
}

impl Default for HdrConfig {
    fn default() -> Self {
        Self { max_luminance_nits: 1000, max_cll_nits: 1000, max_fall_nits: 400, sdr_white_nits: 280 }
    }
}

impl Default for StreamConfig {
    fn default() -> Self {
        Self {
            width:        1920,
            height:       1080,
            bitrate_kbps: 15000,
            fps:          60,
            codec:                "h264".to_string(),
            enable_hdr:           false,
            headless_for_all_apps: true,
            detach_grace_secs:    None,
            idle_teardown_secs:   None,
            allow_level6_dpb:     false,
            nvenc_preset:         1,
            nvenc_aq:             "off".to_string(),
            nvenc_aq_strength:    0,
        }
    }
}

impl Default for AudioConfig {
    fn default() -> Self {
        Self { endpoint_override: String::new() }
    }
}

impl Default for NetworkConfig {
    fn default() -> Self {
        Self { fec_percentage: 10, audio_reserve_kbps: 512, upnp: true, wake_on_lan: true }
    }
}

// ── Loader ────────────────────────────────────────────────────────────────────

const CONFIG_FILENAME: &str = "nova.toml";

/// Template written on first run so the user has a self-documenting file.
const DEFAULT_TOML: &str = r#"# Nova Game Streaming — runtime configuration
# Edit this file to tune streaming settings without recompiling.
# Nova reloads it on every startup.

[stream]
width         = 1920    # VDD boot width  (Moonlight overrides per-session)
height        = 1080    # VDD boot height (Moonlight overrides per-session)
bitrate_kbps  = 15000   # encoder bitrate in Kbps; Moonlight may negotiate lower
fps           = 60      # boot frame rate; Moonlight negotiates the final value
codec                = "h264"  # "h264" | "hevc" | "av1"
enable_hdr           = false   # set true to allow HDR10/HEVC-Main10 even when the VDD
                                # capability query is slow to reflect HDRPlus=true
headless_for_all_apps = true   # route launching apps (Steam/Xbox/RetroArch/Virtual
                                # Desktop) through the VDD. App 1 (Desktop) ALWAYS
                                # mirrors the physical monitor and ignores this.
detach_grace_secs    = 600     # a client that vanishes without saying goodbye
                                # (network drop, app backgrounded) leaves the
                                # session DETACHED: encoding and transmission
                                # stop at once, but the virtual monitor and
                                # everything running on it are held, so a
                                # reconnect within this window resumes instantly.
                                # After it, Nova tears down as if /cancel had
                                # been sent. 0 = hold indefinitely. An explicit
                                # "End Stream" ignores this and ends immediately.
                                # (Old name idle_teardown_secs still works.)
allow_level6_dpb     = false   # allow a 16-frame DPB at 1440p and below, so
                                # reference-frame invalidation can repair a
                                # bigger burst with a P-frame instead of a
                                # keyframe. REQUIRES every client to decode
                                # HEVC level 6.0+. Level 5.1 decoders (Apple
                                # TV, Raspberry Pi, budget Android) cap at 12
                                # and REFUSE a deeper stream outright rather
                                # than degrading, and no handshake reports a
                                # decoder level, so Nova cannot detect this
                                # for you. Leave false unless you know every
                                # client on this host qualifies.
nvenc_preset         = 1       # NVENC preset 1..7 (P1 fastest). Higher presets
                                # search harder for the same bits and cost
                                # encoder time on every frame, which at 4K120
                                # must stay inside 8.3 ms. Ultra-low-latency
                                # tuning either way: no B-frames, no lookahead.
nvenc_aq             = "off"   # adaptive quantisation: "off" | "spatial" |
                                # "temporal" | "both". Spatial moves bits from
                                # busy texture into flat areas (less banding in
                                # skies and shadows, slightly softer foliage).
nvenc_aq_strength    = 0       # spatial AQ strength 1..15; 0 = driver default

[audio]
endpoint_override = ""  # Windows audio endpoint friendly name or GUID;
                        # leave blank to use the system default device

[network]
fec_percentage = 10     # Reed-Solomon FEC parity % (0 = disabled).
                        # Pure overhead on top of the video bitrate. 10% covers
                        # the WiFi drops that leave smeared macroblocks an
                        # infinite GOP cannot repair until the intra-refresh
                        # sweep arrives. Drop to 5 on a wired LAN; do not go
                        # near 20 at high bitrates — 20% at 4K120 added ~20
                        # Mbps of parity and saturated the link (2026-08-07).
audio_reserve_kbps = 512 # bandwidth held back from video for the Opus audio
                        # pipeline. Measured cost is ~140 Kbps (128 Kbps Opus +
                        # framing), so this is ~3.5x headroom. Never takes more
                        # than a quarter of a session's ceiling, so a thin link
                        # degrades its audio share instead of losing its picture.
upnp = true             # Ask the router to forward Nova's WAN ports, so Echo
                        # reaches this host from outside the LAN with no manual
                        # port forwarding. Opens exactly two: the relay's TCP
                        # port and the media UDP port. The Echo control port
                        # 48011 is never opened — it is LAN-only by design.
                        # Leases are finite and renewed, so a crashed Nova
                        # stops renewing and the holes close by themselves.
wake_on_lan = true      # Turn on Wake-on-LAN on this PC's network adapter so
                        # Echo and Moonlight can wake it. false leaves the
                        # adapter as it is (arm it yourself if you want wake).

[echo]
# Echo side-channel — the control/telemetry RPC for Nova's native client.
# Newline-delimited JSON over mutual TLS: a client authenticates with the SAME
# certificate it paired with (nova_paired.json), so pairing is the only way in
# and "Clear Paired Devices" revokes this port too. No shared secret to manage.
enabled = true
port    = 48011
# Echo picture-integrity switches (Moonlight sessions ignore all three).
long_term_refs = false  # LTR references; on = keyframeless loss repair, but see config.rs
still_keyframe = true   # one keyframe when the picture goes still: resets silent client drift
intra_refresh  = true   # the rolling repair sweep on 4K sessions (the moving line)

[echo.signaling]
# Zero-config WAN connections. Leave url empty for LAN-only operation — Nova
# then never contacts any external service. The relay is authenticated by
# certificate PIN (not a public CA), and Nova authenticates to it with the same
# certificate it pairs clients with.
url               = ""   # https:// URL of the signaling relay ("" = disabled)
relay_cert_sha256 = ""   # SHA-256 of the relay's TLS cert, 64 hex chars
poll_timeout_secs = 30   # long-poll hold time (clamped to 5-55)
advertise_url     = ""   # relay URL to ADVERTISE, when it differs from the one
                         # Nova dials. Leave empty and Nova works it out (UPnP
                         # address, else this host's LAN address). Set it when
                         # you forwarded a port by hand: keep `url` on loopback
                         # so the host still reaches its own relay locally.

[hdr]
# HDR10 HEVC SEI luminance parameters — tune to your TV's spec sheet.
# BT.2020 primaries are standard constants and are not configurable.
max_luminance_nits = 1000   # panel peak brightness (HDR600=600, HDR1000=1000, HDR2000=2000)
max_cll_nits       = 1000   # MaxCLL: brightest pixel in the stream (nit)
max_fall_nits      = 400    # MaxFALL: max frame-average light level (nit)
# SDR content brightness on the virtual display while HDR is on — i.e. how
# bright the desktop is on an HDR client. Windows' slider: nits = 80 + 4 x value,
# so 280 = slider 50. 0 = leave Windows' own setting alone. Range 80-480.
sdr_white_nits     = 280

[bugreport]
# The tray's "Report an issue…".
#
# Nova zips the logs, this machine's specifications and a snapshot of the last
# encoded frame, then opens GitHub's issue form already filled in. You attach
# the zip and press submit — nothing is uploaded by Nova, and there is no token
# anywhere in this program.
repository = "Zero19-85/Nova"  # owner/repo the issue is filed against
output_dir = ""                # where the .zip goes; empty = your Desktop
"#;

impl NovaConfig {
    /// Load `nova.toml` from the executable's directory.
    ///
    /// If the file is absent Nova writes the default template and proceeds
    /// with built-in defaults — first-run experience requires no manual setup.
    /// Parse errors are logged and built-in defaults are used so a malformed
    /// config never prevents Nova from starting.
    pub fn load() -> Self {
        let path = Self::config_path();

        if !path.exists() {
            if let Err(e) = std::fs::write(&path, DEFAULT_TOML) {
                println!("⚠️  Could not write default nova.toml ({}): {e}", path.display());
            } else {
                println!("📝 Created default config: {}", path.display());
            }
            return Self::default();
        }

        let text = match std::fs::read_to_string(&path) {
            Ok(t)  => t,
            Err(e) => {
                println!("⚠️  Could not read {} : {e} — using built-in defaults", path.display());
                return Self::default();
            }
        };

        match toml::from_str::<Self>(&text) {
            Ok(cfg) => {
                println!(
                    "⚙️  Config: {} — {}x{}@{}fps  {}  {} Kbps  fec={}%{}",
                    path.display(),
                    cfg.stream.width, cfg.stream.height, cfg.stream.fps,
                    cfg.stream.codec, cfg.stream.bitrate_kbps,
                    cfg.network.fec_percentage,
                    if cfg.stream.enable_hdr { "  HDR10=forced" } else { "" },
                );
                if !cfg.audio.endpoint_override.is_empty() {
                    println!("🔊 Audio endpoint override: \"{}\"", cfg.audio.endpoint_override);
                }
                cfg
            }
            Err(e) => {
                println!("⚠️  nova.toml parse error: {e} — using built-in defaults");
                Self::default()
            }
        }
    }

    /// Record the installer's network choices (`--configure-network`):
    /// `[network] upnp` and `[network] wake_on_lan`, creating `nova.toml` from
    /// the template first if it does not exist yet.
    ///
    /// Edits the two lines in place, keeping every comment and every other
    /// setting the operator has changed. A key an older `nova.toml` lacks is
    /// added under `[network]`. The result is parsed and checked before it is
    /// written, so a failure leaves the existing file untouched.
    pub fn set_network_choices(upnp: bool, wake_on_lan: bool) -> Result<PathBuf, String> {
        let path = Self::config_path();
        let text = if path.exists() {
            std::fs::read_to_string(&path).map_err(|e| format!("reading {}: {e}", path.display()))?
        } else {
            DEFAULT_TOML.to_string()
        };
        let text = set_bool_in_section(&text, "network", "upnp", upnp);
        let text = set_bool_in_section(&text, "network", "wake_on_lan", wake_on_lan);

        let check: NovaConfig = toml::from_str(&text)
            .map_err(|e| format!("{} would not parse after the edit: {e}", path.display()))?;
        if check.network.upnp != upnp || check.network.wake_on_lan != wake_on_lan {
            return Err(format!("{}: the edit did not take effect (duplicate keys?)", path.display()));
        }
        std::fs::write(&path, text).map_err(|e| format!("writing {}: {e}", path.display()))?;
        Ok(path)
    }

    fn config_path() -> PathBuf {
        std::env::current_exe()
            .ok()
            .and_then(|p| p.parent().map(|d| d.join(CONFIG_FILENAME)))
            .unwrap_or_else(|| PathBuf::from(CONFIG_FILENAME))
    }
}

/// Set `key = value` inside `[section]` of a TOML document, preserving the
/// rest of the line (alignment and trailing comment) and the file's line
/// endings. A missing key is inserted directly under the section header; a
/// missing section is appended.
fn set_bool_in_section(text: &str, section: &str, key: &str, value: bool) -> String {
    let eol = if text.contains("\r\n") { "\r\n" } else { "\n" };
    let value = if value { "true" } else { "false" };
    let header = format!("[{section}]");
    let mut lines: Vec<String> = text.lines().map(str::to_string).collect();

    let Some(start) = lines.iter().position(|l| l.trim() == header) else {
        let mut out = text.to_string();
        if !out.is_empty() && !out.ends_with('\n') {
            out.push_str(eol);
        }
        out.push_str(&format!("{eol}{header}{eol}{key} = {value}{eol}"));
        return out;
    };
    let end = lines[start + 1..]
        .iter()
        .position(|l| l.trim_start().starts_with('['))
        .map_or(lines.len(), |i| start + 1 + i);

    let is_key = |l: &str| {
        let t = l.trim_start();
        t.strip_prefix(key).is_some_and(|rest| rest.trim_start().starts_with('='))
    };
    match (start + 1..end).find(|&i| is_key(&lines[i])) {
        Some(i) => {
            let line = &lines[i];
            let eq = line.find('=').expect("is_key found '='");
            let rest = &line[eq + 1..];
            let ws = rest.len() - rest.trim_start().len();
            let token = &rest[ws..];
            let token_len = token.find(|c: char| c.is_whitespace() || c == '#').unwrap_or(token.len());
            lines[i] = format!("{}{}{}{}", &line[..eq + 1], &rest[..ws], value, &token[token_len..]);
        }
        None => lines.insert(start + 1, format!("{key} = {value}")),
    }

    let mut out = lines.join(eol);
    if text.ends_with('\n') {
        out.push_str(eol);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every install predates `sdr_white_nits`, and its `[hdr]` table has the
    /// three luminance keys only — it must still get slider 50, not Windows'
    /// 80-nit default, or upgrading changes nothing the operator can see.
    #[test]
    fn sdr_white_defaults_to_slider_fifty_on_an_existing_hdr_table() {
        let old: NovaConfig = toml::from_str(
            "[hdr]\nmax_luminance_nits = 1000\nmax_cll_nits = 1000\nmax_fall_nits = 400\n",
        ).unwrap();
        assert_eq!(old.hdr.sdr_white_nits, 280);
        let off: NovaConfig = toml::from_str("[hdr]\nsdr_white_nits = 0\n").unwrap();
        assert_eq!(off.hdr.sdr_white_nits, 0, "0 must survive as 'leave Windows alone'");
    }

    /// An install that had tuned the old name must keep its tuning across the
    /// rename — silently adopting the new default would change teardown
    /// behaviour on an upgrade, which is exactly the kind of surprise a
    /// deprecated alias exists to prevent.
    #[test]
    fn the_deprecated_grace_name_is_still_honoured() {
        let legacy: NovaConfig = toml::from_str("[stream]\nidle_teardown_secs = 90\n").unwrap();
        assert_eq!(legacy.stream.detach_grace(), 90);

        // The current name wins when both are present.
        let both: NovaConfig =
            toml::from_str("[stream]\nidle_teardown_secs = 90\ndetach_grace_secs = 42\n").unwrap();
        assert_eq!(both.stream.detach_grace(), 42);

        // Absent entirely ⇒ the default, not zero. A zero here would mean
        // "hold detached sessions forever", which is the opposite of the
        // intended behaviour and would leak virtual monitors.
        let empty: NovaConfig = toml::from_str("").unwrap();
        assert_eq!(empty.stream.detach_grace(), DEFAULT_DETACH_GRACE_SECS);
        assert_eq!(NovaConfig::default().stream.detach_grace(), DEFAULT_DETACH_GRACE_SECS);

        // Explicit zero is a real choice and must survive as one.
        let never: NovaConfig = toml::from_str("[stream]\ndetach_grace_secs = 0\n").unwrap();
        assert_eq!(never.stream.detach_grace(), 0);
    }

    /// The shipped template must parse, and must agree with the built-in
    /// defaults — a template that drifts from `Default` hands new installs a
    /// different configuration from upgraded ones.
    #[test]
    fn the_default_template_parses_and_matches_the_builtin_defaults() {
        let from_template: NovaConfig =
            toml::from_str(DEFAULT_TOML).expect("shipped nova.toml template must parse");
        let built_in = NovaConfig::default();

        assert_eq!(from_template.stream.detach_grace(), built_in.stream.detach_grace());
        assert_eq!(
            from_template.network.audio_reserve_kbps,
            built_in.network.audio_reserve_kbps,
        );
        assert_eq!(from_template.network.fec_percentage, built_in.network.fec_percentage);
        assert_eq!(from_template.stream.fps, built_in.stream.fps);
        assert_eq!(from_template.stream.nvenc_preset(), built_in.stream.nvenc_preset());
        assert_eq!(from_template.stream.nvenc_aq_mode(), built_in.stream.nvenc_aq_mode());
        assert_eq!(from_template.stream.nvenc_aq_strength, built_in.stream.nvenc_aq_strength);
    }

    /// An existing nova.toml has none of the encoder tuning keys and must keep
    /// the encoder it always had: P1, AQ off.
    #[test]
    fn encoder_tuning_defaults_to_the_old_encoder_and_parses_every_aq_name() {
        let old: NovaConfig = toml::from_str("[stream]
fps = 120
").unwrap();
        assert_eq!(old.stream.nvenc_preset(), 1);
        assert_eq!(old.stream.nvenc_aq_mode(), 0);

        let p: NovaConfig = toml::from_str("[stream]
nvenc_preset = 9
").unwrap();
        assert_eq!(p.stream.nvenc_preset(), 7, "clamped to P7");

        assert_eq!(parse_aq("Spatial"), Some(AQ_SPATIAL));
        assert_eq!(parse_aq("temporal"), Some(AQ_TEMPORAL));
        assert_eq!(parse_aq("both"), Some(AQ_SPATIAL | AQ_TEMPORAL));
        assert_eq!(parse_aq(" off "), Some(0));
        assert_eq!(parse_aq("max"), None);
    }

    #[test]
    fn network_choice_replaces_the_value_and_keeps_the_comment() {
        let text = "[network]\nupnp = true             # forward ports\nfec_percentage = 10\n";
        let out = set_bool_in_section(text, "network", "upnp", false);
        assert_eq!(out, "[network]\nupnp = false             # forward ports\nfec_percentage = 10\n");
    }

    #[test]
    fn network_choice_inserts_a_missing_key_and_section() {
        let older = "[stream]\nfps = 60\n\n[network]\nfec_percentage = 10\n\n[hdr]\nmax_cll_nits = 1000\n";
        let out = set_bool_in_section(older, "network", "wake_on_lan", false);
        let cfg: NovaConfig = toml::from_str(&out).unwrap();
        assert!(!cfg.network.wake_on_lan);
        assert_eq!(cfg.network.fec_percentage, 10);
        assert_eq!(cfg.hdr.max_cll_nits, 1000);

        let out = set_bool_in_section("[stream]\nfps = 60\n", "network", "upnp", false);
        let cfg: NovaConfig = toml::from_str(&out).unwrap();
        assert!(!cfg.network.upnp && cfg.stream.fps == 60);
    }

    #[test]
    fn network_choice_on_the_template_touches_only_its_key() {
        let out = set_bool_in_section(DEFAULT_TOML, "network", "upnp", false);
        let out = set_bool_in_section(&out, "network", "wake_on_lan", false);
        let cfg: NovaConfig = toml::from_str(&out).unwrap();
        assert!(!cfg.network.upnp && !cfg.network.wake_on_lan);
        assert_eq!(out.lines().count(), DEFAULT_TOML.lines().count());
        let changed = DEFAULT_TOML.lines().zip(out.lines()).filter(|(a, b)| a != b).count();
        assert_eq!(changed, 2);
    }

    #[test]
    fn network_choice_keeps_crlf_line_endings() {
        let text = "[network]\r\nupnp = true\r\n";
        let out = set_bool_in_section(text, "network", "wake_on_lan", true);
        assert_eq!(out, "[network]\r\nwake_on_lan = true\r\nupnp = true\r\n");
    }
}
