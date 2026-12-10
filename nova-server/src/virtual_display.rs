//! Lifecycle orchestration for the "Virtual Desktop" (App 5) feature.
//!
//! Nova does **not** fork or build a display driver. We drive the
//! community-maintained, Microsoft-signed Virtual Display Driver (VDD)
//! project as an external dependency, exactly the way Sunshine treats
//! optional helper drivers (ViGEmBus, Steam Streaming Speakers):
//!
//!   - Upstream:        <https://github.com/VirtualDrivers/Virtual-Display-Driver>
//!   - Local reference: C:\VDD.Control.25.7.23 (pre-built package for this dev box)
//!       - SignedDrivers\x86\VDD\MttVDD.inf  — UMDF/IddCx driver, installs as
//!         a ROOT-enumerated software device, hardware id `Root\MttVDD`
//!         (see [Standard.NTamd64] section of the .inf).
//!       - SignedDrivers\x86\VDD\MttVDD.dll  — the IddCx driver binary
//!       - The ROOT-enumerated devnode is created from the .inf by Nova
//!         itself (`nova-server.exe --install-vdd`, native SetupAPI — see
//!         [`VirtualDisplay::install_driver`]); no devcon.exe is shipped.
//!       - Dependencies\vdd_settings.xml     — declares the resolution /
//!         refresh-rate table the driver advertises to Windows.
//!
//! ## Big picture
//!
//! Module owns one [`VirtualDisplay`] instance, created once at startup and
//! held for the lifetime of the process. `Root\MttVDD` is enabled once, at
//! boot, via [`VirtualDisplay::ensure_enabled_at_boot`], and stays enabled
//! for the whole process lifetime. When the Moonlight client launches App 5:
//!
//!   1. [`VirtualDisplay::configure_mode`] — make the already-enabled driver
//!      advertise a mode matching the client's negotiated resolution/fps.
//!   2. [`VirtualDisplay::activate_for_stream`] — make the virtual monitor
//!      the new desktop primary, and fully detach the physical display
//!      path(s) from the CCD topology (true headless).
//!   3. main.rs's capture loop is re-pointed at the new primary (see "DXGI
//!      Handoff Strategy" below — this is the part that touches capture.rs /
//!      shim.cpp and is intentionally NOT scaffolded here yet).
//!
//! On stream end, [`VirtualDisplay::deactivate_after_stream`] reverses all of
//! the above, restoring the host to exactly the state it was in before the
//! client connected.
//!
//! ## DXGI Handoff Strategy (Task 2 — design notes, not yet implemented)
//!
//! Today, `capture.rs::DesktopCapturer::new()` always duplicates
//! `adapter.EnumOutputs(0)` — i.e. "whatever Windows currently calls output
//! 0", which in practice is the physical primary. Swapping the primary to the
//! virtual display invalidates that duplication handle (DXGI_ERROR_ACCESS_LOST
//! at minimum, possibly a different adapter enumeration order entirely since
//! IddCx adapters are their own LUID).
//!
//! Planned sequence for `App 5` start:
//!
//!   1. `activate_for_stream()` runs steps 1-2 above. At this point Windows
//!      has a NEW primary display whose GDI device name (e.g. `\\.\DISPLAY3`)
//!      we capture in `VirtualDisplay::active_device_name()`.
//!   2. main.rs's capture loop must be told to tear down its current
//!      `DesktopCapturer` + `Encoder` and rebuild both against the new
//!      output. Concretely (future work, NOT in this file):
//!        - `capture.rs` gains `DesktopCapturer::for_output_matching(name: &str)`
//!          — same as `new()` but iterates `adapter.EnumOutputs(i)` for i in
//!          0.. until `IDXGIOutput::GetDesc().DeviceName` matches `name`,
//!          across ALL adapters returned by `IDXGIFactory1::EnumAdapters`
//!          (the IddCx adapter is a distinct adapter, not just a new output
//!          on adapter 0).
//!        - `shim.cpp` needs a `ReinitEncoder(width, height)` export
//!          (sibling to the existing `ReconfigureBitrate`, see
//!          encoder.rs:67) since the virtual display's resolution generally
//!          differs from the physical one — VP rects, NV12 staging texture,
//!          and NVENC session all need to be rebuilt at the new size.
//!        - main.rs's main loop needs a "capture target changed" flag (set by
//!          `activate_for_stream`/`deactivate_after_stream`) that causes it to
//!          drop + recreate `DesktopCapturer` and call `ReinitEncoder` before
//!          the next `AcquireNextFrame`.
//!   3. [`VirtualDisplay::deactivate_other_paths`] clears
//!      `DISPLAYCONFIG_PATH_ACTIVE` on every CCD path except the virtual
//!      display's, via `SetDisplayConfig(SDC_USE_SUPPLIED_DISPLAY_CONFIG)`.
//!      This is the "true headless" mechanism and replaces the earlier
//!      `SC_MONITORPOWER`/`sleep_displays()` approach: monitor standby risked
//!      breaking DXGI duplication of a physical output that then lost power,
//!      whereas detaching the path entirely is safe since capture has
//!      already moved to the virtual output by this point.
//!
//! Reverse sequence for stream stop is `deactivate_after_stream()` —
//! [`VirtualDisplay::restore_topology`] re-applies the topology snapshot
//! taken before activation (forcing the virtual display's path inactive) —
//! followed by the mirror-image capture/encoder rebind back to the physical
//! output.
//!
//! ## Cargo.toml audit note
//!
//! The GDI calls used below (`EnumDisplayDevicesW`, `EnumDisplaySettingsW`,
//! `ChangeDisplaySettingsExW` — the latter now only in the `#[ignore]`d
//! diagnostic tests, see "Primary-display switching" below) are covered by
//! `Win32_Graphics_Gdi`. The SetupAPI calls used for driver detection/enable/
//! disable need `Win32_Devices_DeviceAndDriverInstallation` +
//! `Win32_Devices_Properties` (for `CM_Get_DevNode_Status`). The CCD topology
//! calls (`QueryDisplayConfig`/`SetDisplayConfig`/`DisplayConfigGetDeviceInfo`)
//! need `Win32_Devices_Display`. All of the above are present in `Cargo.toml`.
//! No new crates required — flagging per repo rule #1. (The audio-endpoint
//! cache/restore that used `Win32_Media_Audio`/`Win32_System_Com` here moved
//! to `crate::audio` in Phase 15.1 — single-owner endpoint lifecycle.)
//!
//! ## Primary-display switching: CCD, not legacy GDI
//!
//! [`VirtualDisplay::set_primary_display`] uses the modern Connecting and
//! Configuring Displays (CCD) topology API
//! (`QueryDisplayConfig`/`SetDisplayConfig`), repositioning CCD source modes
//! so the target display's source sits at desktop origin `(0, 0)` — which is
//! what GDI treats as "primary". The legacy
//! `ChangeDisplaySettingsExW`/`CDS_SET_PRIMARY` path was tried first and
//! returns `DISP_CHANGE_FAILED` outright on this driver stack, even as a true
//! no-op on the already-primary display (kept as `#[ignore]`d diagnostics:
//! `enum_modes_diagnostic`, `set_primary_noop_diagnostic`).

use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Instant;

use windows::core::{GUID, HRESULT, PCWSTR};
use windows::Win32::Foundation::{ERROR_ACCESS_DENIED, ERROR_INSUFFICIENT_BUFFER, HWND, LUID, POINTL};
use windows::Win32::Graphics::Gdi::{EnumDisplayDevicesW, DISPLAY_DEVICEW};
#[cfg(test)]
use windows::Win32::Graphics::Gdi::{
    ChangeDisplaySettingsExW, EnumDisplaySettingsW,
    CDS_NORESET, CDS_SET_PRIMARY, CDS_TYPE, CDS_UPDATEREGISTRY,
    DEVMODEW, DISPLAY_DEVICE_PRIMARY_DEVICE, DM_POSITION, ENUM_CURRENT_SETTINGS,
};
use windows::Win32::Devices::Display::{
    DisplayConfigGetDeviceInfo, DisplayConfigSetDeviceInfo,
    GetDisplayConfigBufferSizes, QueryDisplayConfig, SetDisplayConfig,
    DISPLAYCONFIG_DEVICE_INFO_GET_SDR_WHITE_LEVEL, DISPLAYCONFIG_DEVICE_INFO_GET_SOURCE_NAME,
    DISPLAYCONFIG_DEVICE_INFO_HEADER, DISPLAYCONFIG_DEVICE_INFO_TYPE, DISPLAYCONFIG_SDR_WHITE_LEVEL,
    DISPLAYCONFIG_MODE_INFO, DISPLAYCONFIG_MODE_INFO_TYPE_SOURCE,
    DISPLAYCONFIG_PATH_INFO, SET_DISPLAY_CONFIG_FLAGS,
    DISPLAYCONFIG_SOURCE_DEVICE_NAME, DISPLAYCONFIG_TOPOLOGY_ID, QDC_ALL_PATHS,
    QDC_DATABASE_CURRENT, QDC_ONLY_ACTIVE_PATHS, QUERY_DISPLAY_CONFIG_FLAGS, SDC_ALLOW_CHANGES,
    SDC_APPLY, SDC_SAVE_TO_DATABASE, SDC_TOPOLOGY_EXTEND, SDC_USE_SUPPLIED_DISPLAY_CONFIG,
};

// SDC_FORCE_MODE_ENUMERATION = 0x00001000 (wingdi.h) — not re-exported by
// windows-rs 0.58's Win32_Devices_Display, so defined locally at its standard value.
// Forces SetDisplayConfig to re-interrogate all connected GPU outputs and rebuild
// the display topology from scratch; used as a last-resort fallback when
// SDC_USE_SUPPLIED_DISPLAY_CONFIG fails with ERROR_INVALID_PARAMETER (87) because
// the saved snapshot is stale after a 4K/HDR session teardown race.
const SDC_FORCE_MODE_ENUMERATION: SET_DISPLAY_CONFIG_FLAGS = SET_DISPLAY_CONFIG_FLAGS(0x0000_1000);
use windows::Win32::Devices::DeviceAndDriverInstallation::{
    CM_Get_DevNode_Status, CM_DEVNODE_STATUS_FLAGS, CM_PROB, CM_PROB_DISABLED, CR_SUCCESS,
    SetupDiCallClassInstaller, SetupDiCreateDeviceInfoList, SetupDiCreateDeviceInfoW,
    SetupDiDestroyDeviceInfoList, SetupDiEnumDeviceInfo, SetupDiGetClassDevsW,
    SetupDiGetDeviceRegistryPropertyW, SetupDiGetINFClassW, SetupDiSetClassInstallParamsW,
    SetupDiSetDeviceRegistryPropertyW, UpdateDriverForPlugAndPlayDevicesW,
    DICD_GENERATE_ID, DICS_DISABLE, DICS_ENABLE, DICS_FLAG_GLOBAL, DIF_PROPERTYCHANGE,
    DIF_REGISTERDEVICE, DIF_REMOVE, DIGCF_ALLCLASSES, DIGCF_PRESENT, INSTALLFLAG_FORCE,
    MAX_CLASS_NAME_LEN,
    DI_REMOVEDEVICE_GLOBAL, GUID_DEVCLASS_DISPLAY, GUID_DEVCLASS_MONITOR, HDEVINFO,
    SP_CLASSINSTALL_HEADER, SP_DEVINFO_DATA, SP_PROPCHANGE_PARAMS, SP_REMOVEDEVICE_PARAMS,
    SPDRP_FRIENDLYNAME, SPDRP_HARDWAREID,
};
use windows::Win32::System::Registry::{
    RegCloseKey, RegCreateKeyExW, RegOpenKeyExW, RegQueryValueExW, RegSetValueExW,
    HKEY, HKEY_LOCAL_MACHINE, KEY_READ, KEY_SET_VALUE, REG_OPTION_NON_VOLATILE, REG_SZ,
    REG_VALUE_TYPE,
};

// NOTE (Phase 15.1): this module no longer touches the default audio endpoint.
// It used to cache/restore it (`saved_audio_endpoint`) in parallel with
// `audio.rs`'s SinkGuard — two independent owners of one device, which could
// cache the virtual sink as the "real" endpoint and restore the system TO the
// sink (host stuck silent). `crate::audio` is now the single owner
// (`arm_endpoint_restore` / `emergency_restore_default_endpoint`); the display
// module only sequences its calls (see `emergency_restore_for_shutdown`).

/// Upstream project (for `ensure_installed`'s download step). Kept as a
/// constant so the release asset can be bumped without touching logic.
///
/// Pinned to the 25.7.23 release's portable "VDD Control" zip — the same
/// package as the local reference copy (C:\VDD.Control.25.7.23). The
/// `/releases/latest/download/Virtual.Display.Driver.zip` URL previously
/// here 404s; that filename isn't attached to any release.
const VDD_RELEASE_ZIP_URL: &str =
    "https://github.com/VirtualDrivers/Virtual-Display-Driver/releases/download/25.7.23/VDD.Control.25.7.23.zip";

/// Root-enumerated hardware ID the driver registers under — from
/// `MttVDD.inf`'s `[Standard.NTamd64]` section:
/// `%DeviceName% = MyDevice_Install, Root\MttVDD`.
const VDD_HARDWARE_ID: &str = "Root\\MttVDD";

/// INF file name inside the signed driver package
/// (`SignedDrivers\x86\VDD\MttVDD.inf`).
const VDD_INF_NAME: &str = "MttVDD.inf";

/// `HKLM\SOFTWARE\MikeTheTech\VirtualDisplayDriver` — registry key MttVDD.dll
/// consults at startup for the [`VDD_REGISTRY_VALUE`] (`VDDPATH`) string
/// value, the directory containing its `vdd_settings.xml` / `option.txt` /
/// `adapter.txt`. Confirmed via strings extracted from the installed
/// `MttVDD.dll` ("Failed to open registry key for path" /
/// "SOFTWARE\MikeTheTech\VirtualDisplayDriver" / "VDDPATH"); falls back to
/// `C:\VirtualDisplayDriver\vdd_settings.xml` (or `C:\IddSampleDriver\...`)
/// if the key/value is absent — neither of which exists on this dev box, so
/// [`VirtualDisplay::configure_mode`] points it at Nova's own copy under
/// `install_dir\Dependencies`.
const VDD_REGISTRY_KEY: &str = r"SOFTWARE\MikeTheTech\VirtualDisplayDriver";

/// REG_SZ value name under [`VDD_REGISTRY_KEY`] holding the settings
/// directory path.
const VDD_REGISTRY_VALUE: &str = "VDDPATH";

/// `DISPLAYCONFIG_PATH_INFO::flags` bit marking a path as part of the active
/// desktop topology. Documented in `wingdi.h` but not exported by
/// `windows-rs` 0.58's `Win32_Devices_Display` — defined locally at its
/// standard value. Used by [`VirtualDisplay::deactivate_other_paths`] and
/// [`VirtualDisplay::restore_topology`] to flip paths active/inactive.
const DISPLAYCONFIG_PATH_ACTIVE: u32 = 0x0000_0001;

/// Hardware ID of the *monitor child devnode* MttVDD creates each time the
/// adapter devnode is enabled (EDID vendor "MTT", product 0x1337) — verified
/// on this dev box via `Get-PnpDeviceProperty DEVPKEY_Device_HardwareIds` →
/// `MONITOR\MTT1337`. Every devnode enable/disable cycle can leave the
/// previous monitor instance behind as a non-present ("phantom") devnode;
/// [`VirtualDisplay::cleanup_phantom_monitors`] removes those so Device
/// Manager doesn't accumulate one ghost "Generic Monitor" per session.
const VDD_MONITOR_HWID: &str = "MONITOR\\MTT1337";

/// Everything a dying process needs to put the desktop back on the physical
/// monitor(s), captured by [`VirtualDisplay::activate_for_stream`] and
/// consumed either by the normal [`VirtualDisplay::deactivate_after_stream`]
/// path or by [`emergency_restore_for_shutdown`] when the OS is tearing the
/// process down (console close, logoff, shutdown, WM_ENDSESSION).
struct EmergencySnapshot {
    topology: (Vec<DISPLAYCONFIG_PATH_INFO>, Vec<DISPLAYCONFIG_MODE_INFO>),
    /// GDI name of the active virtual display (`\\.\DISPLAYn`).
    device_name: String,
}

/// Armed while a virtual-display session is active; disarmed on normal
/// deactivation. `take()` is the claim: whichever path (normal teardown or
/// emergency handler) takes it first performs the restore, the other no-ops.
static EMERGENCY_SNAPSHOT: std::sync::Mutex<Option<EmergencySnapshot>> =
    std::sync::Mutex::new(None);

// ── Physical-display mode baseline ────────────────────────────────────────
//
// The topology restore below puts the physical monitor's *path* back, and it
// reports success when it does — but it does not guarantee the monitor comes
// back at the MODE it had. Measured live (2026-08-16, 4K120 session torn down
// by a service stop): `restore_topology` returned 0 and logged "Restored the
// original display topology", and the committed source mode on `\\.\DISPLAY1`
// — a 2560x1440 panel — was **1024x768**. The service log shows the same
// number reported by the Worker on nine of the eleven session boundaries in
// that log: the operator's monitor had been coming back at a fallback mode all
// day.
//
// Why the existing restore cannot fix that on its own: every path that
// re-lights a physical output hands the mode decision to Windows.
// `SDC_TOPOLOGY_EXTEND` (the boot isolate, and `restore_topology`'s stale-
// coordinate fallback) derives modes itself; `SDC_ALLOW_CHANGES` lets
// SetDisplayConfig re-resolve a supplied mode it dislikes; and the snapshot
// `restore_topology` replays is `QDC_DATABASE_CURRENT`, which is the CCD
// *database's* idea of the topology and therefore inherits whatever the last
// activation persisted with `SDC_SAVE_TO_DATABASE`. Once Windows has guessed
// wrong once, the guess is what gets faithfully restored forever after.
//
// So the mode is cached explicitly, before the stream touches anything, and
// pushed back explicitly afterwards — this module stops relying on Windows to
// remember and instead verifies what was committed (the same "never trust the
// success code, read back the commit" rule `force_resolution` already follows
// for refresh rate).
//
// The cache is persisted next to the exe rather than kept in memory only,
// because under the Master/Worker split the process that captures the baseline
// is frequently NOT the process that restores it: a Worker is respawned on
// sign-out, session swap, lock-screen upgrade, crash, and after the service's
// 6 s grace expires. The replacement Worker heals the orphaned topology in
// `ensure_enabled_at_boot` — and without a persisted baseline it would heal the
// topology and leave the mode wrong, which is the bug.

/// One physical display's committed mode, as observed while no virtual display
/// was in the way.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PhysicalMode {
    /// GDI device name (`\\.\DISPLAY1`) — the same key `force_resolution` and
    /// `path_is_device` target by.
    pub device: String,
    pub width: u32,
    pub height: u32,
    /// Whole Hz, rounded from the committed rational. Windows reports a
    /// nominal 60 Hz mode as 59.951 Hz, so this is compared with a tolerance
    /// (see [`PhysicalMode::matches`]) rather than for equality.
    pub refresh_hz: u32,
}

impl PhysicalMode {
    /// True when a committed mode is close enough to this baseline that
    /// re-asserting it would be a no-op.
    ///
    /// Size must match exactly; refresh is compared with the same ±1.5 Hz
    /// tolerance `force_resolution` uses to verify its own commits, because
    /// the OS reports the rational timing it actually programmed (59.951 Hz
    /// for a "60 Hz" mode) and an exact test would re-assert on every single
    /// teardown forever.
    fn matches(&self, width: u32, height: u32, refresh_hz: u32) -> bool {
        self.width == width
            && self.height == height
            && (self.refresh_hz as i64 - refresh_hz as i64).abs() <= 1
    }
}

/// Whether a detached session's display could be re-used as-is.
///
/// Deliberately carries the reason for a refusal rather than being a bare bool:
/// the caller logs it, and "why did this reconnect pay a full display cycle?"
/// is otherwise unanswerable from the log.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Resume {
    /// The live virtual display already IS what the session needs. Nothing was
    /// touched; the session may start encoding immediately.
    Reused,
    /// Not usable as-is. The caller must run the full
    /// [`VirtualDisplay::activate_for_stream`].
    Mismatch(String),
}

/// File holding the baseline between processes. Plain `device=WxH@Hz` lines:
/// the structure is fixed, a human can read and correct it, and it needs no
/// JSON dependency (repo rule #2).
const DISPLAY_BASELINE_PATH: &str = "nova_display_baseline.txt";

/// Process-local copy of the baseline, so the common path (capture and restore
/// in the same Worker) never touches the disk.
static PHYSICAL_BASELINE: std::sync::Mutex<Vec<PhysicalMode>> =
    std::sync::Mutex::new(Vec::new());

/// A NUL-terminated UTF-16 copy of `s`, for `PCWSTR` arguments.
fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

/// Next to the exe, never CWD-relative — the SCM sets CWD to System32, exactly
/// as [`crate::pairing`]'s store explains.
fn display_baseline_file() -> PathBuf {
    std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(|d| d.join(DISPLAY_BASELINE_PATH)))
        .unwrap_or_else(|| PathBuf::from(DISPLAY_BASELINE_PATH))
}

fn serialize_baseline(modes: &[PhysicalMode]) -> String {
    let mut out = String::new();
    for m in modes {
        out.push_str(&format!("{}={}x{}@{}\n", m.device, m.width, m.height, m.refresh_hz));
    }
    out
}

/// Tolerant by design: a line that doesn't parse is skipped, not fatal. A
/// corrupt baseline must never stop Nova from starting — the worst case is the
/// pre-fix behaviour (Windows picks the mode).
fn parse_baseline(text: &str) -> Vec<PhysicalMode> {
    let mut out = Vec::new();
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let Some((device, mode)) = line.split_once('=') else { continue };
        let Some((size, hz)) = mode.split_once('@') else { continue };
        let Some((w, h)) = size.split_once(['x', 'X']) else { continue };
        let (Ok(width), Ok(height), Ok(refresh_hz)) =
            (w.trim().parse::<u32>(), h.trim().parse::<u32>(), hz.trim().parse::<u32>())
        else {
            continue;
        };
        if width == 0 || height == 0 {
            continue;
        }
        out.push(PhysicalMode { device: device.trim().to_string(), width, height, refresh_hz });
    }
    out
}

/// Set once [`emergency_restore_for_shutdown`] has actually restored the
/// topology, so a subsequently-running `deactivate_after_stream` (the tokio
/// signal path also fires on shutdown) skips the display/audio mutations
/// instead of re-applying them against an already-restored desktop.
static EMERGENCY_FIRED: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);

/// Synchronous, blocking display-state recovery for process-death paths.
///
/// Called from the console control handler (CTRL_CLOSE/LOGOFF/SHUTDOWN) and
/// the session-monitor window's WM_ENDSESSION arm (see `shutdown.rs`) — the
/// same pattern Apollo uses (`lifetime::exit_sunshine(0, false)` blocks the
/// handler thread until the display_device deinit guard has restored the
/// topology). Windows terminates the process the moment those handlers
/// return, so this MUST complete before returning; every step is synchronous.
///
/// Idempotent and thread-safe: the first caller claims the snapshot, later
/// callers (or the normal teardown racing it) find `None` and return
/// immediately.
pub fn emergency_restore_for_shutdown() {
    // Pointer settings first, and outside the snapshot check: they are armed
    // whenever a session starts, independently of whether a virtual display
    // was ever involved. Claim-once, so the ordinary teardown path calling it
    // too is a no-op rather than a conflict. Cheap enough to run before the
    // expensive display work, which is what a shutdown deadline may cut short.
    crate::input::restore_pointer_ballistics();
    let Some(snap) = EMERGENCY_SNAPSHOT.lock().unwrap().take() else {
        // No active virtual-display session — but a NON-VDD stream may still
        // have the sink swap engaged (audio state is armed independently of the
        // display snapshot). The restore is claim-once and a quiet no-op when
        // nothing is armed.
        crate::audio::emergency_restore_default_endpoint();
        return;
    };
    EMERGENCY_FIRED.store(true, std::sync::atomic::Ordering::SeqCst);
    println!("🚨 Emergency display restore — process is being terminated mid-stream");

    // 1. Physical topology back first (the user-visible part). restore_topology
    //    falls back to SDC_FORCE_MODE_ENUMERATION on error 87, which rebuilds
    //    the topology from what is physically connected — exactly right here.
    //
    //    Skipped when the secure desktop already owns the input: SetDisplayConfig
    //    is denied there (error 5 — seen live 2026-08-11 on every sign-out), so
    //    the call can only burn time and print a diagnostic dump on a path that
    //    is often blocking a session teardown. The devnode disable below still
    //    runs, and whichever Worker starts next restores the topology from the
    //    Default desktop where it actually works.
    if crate::capture::desktop_switch::current_input_desktop()
        == crate::capture::desktop_switch::InputDesktop::Secure
    {
        println!("⏭️  Emergency: secure desktop owns the input — skipping the CCD restore \
            (denied there); parking the devnode instead");
    } else {
        match VirtualDisplay::restore_topology(&snap.topology, Some(&snap.device_name)) {
            Ok(()) => println!("🖥️  Emergency: physical display topology restored"),
            Err(e) => println!("⚠️  Emergency topology restore: {e}"),
        }
        // Let DWM commit the path change before the devnode disappears — same
        // settle deactivate_after_stream uses to avoid the error-87 race.
        std::thread::sleep(std::time::Duration::from_millis(250));
    }

    // 2. Hardware-disable the VDD devnode so the next boot cannot resurrect
    //    the headless topology from the CCD database.
    match VirtualDisplay::set_enabled_native(false) {
        Ok(true) => println!("🕶️  Emergency: Root\\MttVDD devnode disabled"),
        Ok(false) => println!("⚠️  Emergency: Root\\MttVDD devnode not found"),
        Err(e) => println!("⚠️  Emergency devnode disable: {e}"),
    }

    // 3. Default audio endpoint back to the real speakers — claim-once through
    //    the single owner in audio.rs (whichever of this path or the normal
    //    stop runs first performs the restore; the other no-ops).
    crate::audio::emergency_restore_default_endpoint();

    println!("✅ Emergency restore complete — safe to terminate");
}

/// Snapshot of the physical display that was primary before Nova switched to
/// the virtual one. Used only by the `#[ignore]`d CCD/GDI diagnostics below —
/// [`VirtualDisplay::activate_for_stream`]/[`VirtualDisplay::deactivate_after_stream`]
/// now save/restore the full CCD topology instead (see `saved_topology`).
#[cfg(test)]
struct DisplaySnapshot {
    /// GDI device name, e.g. `\\.\DISPLAY1` (from `EnumDisplayDevicesW`).
    device_name: String,
    width: u32,
    height: u32,
    refresh_hz: u32,
    /// Desktop-coordinate origin (`DEVMODEW.dmPosition`) — needed because
    /// exactly one display must sit at (0,0) and switching primary means
    /// re-positioning both displays.
    position: (i32, i32),
}

/// One display in the Worker's view of the live desktop topology, produced by
/// [`VirtualDisplay::enumerate_displays`]. See that method for why only the
/// Worker can build this.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DisplayInfo {
    /// GDI device name (`\\.\DISPLAY1`) — the stable targeting key, and
    /// exactly what `DesktopCapture::rebind` already takes.
    pub device_name: String,
    /// Human-readable adapter/device string for a client's UI.
    pub label: String,
    /// Committed source-mode size (what the desktop renders at).
    pub width: u32,
    pub height: u32,
    /// Committed refresh in whole Hz; 0 when the path reports none.
    pub refresh_hz: u32,
    /// This display's source sits at the desktop origin.
    pub is_primary: bool,
    /// This is Nova's virtual display (MttVDD), not a physical monitor.
    pub is_virtual: bool,
    /// Advanced Color currently on.
    pub hdr_active: bool,
    /// Advanced Color supported.
    pub hdr_capable: bool,
}

/// Owns the lifecycle of the virtual display device for the duration of the
/// Nova process. One instance, created at startup, reused across
/// connect/disconnect cycles.
pub struct VirtualDisplay {
    /// Where Nova keeps the driver package (`MttVDD.inf` + `vdd_settings.xml`), e.g.
    /// `<exe_dir>\VirtualDisplayDriver\`. Mirrors
    /// `app_launcher::retroarch_dir()`'s pattern.
    install_dir: PathBuf,

    /// Set while Nova currently has the virtual monitor enabled/primary.
    /// Lets `deactivate_after_stream` no-op safely if called twice, and lets
    /// a future "is a virtual-desktop session active?" check exist without
    /// re-querying the device tree.
    active: bool,

    /// CCD topology as persisted in the database (`QDC_DATABASE_CURRENT`),
    /// captured by `activate_for_stream` before any mutation. `None` when
    /// inactive.
    ///
    /// NOT re-applied to `SetDisplayConfig` directly — every variant tried
    /// (`QDC_ALL_PATHS`, `QDC_ONLY_ACTIVE_PATHS`, `QDC_DATABASE_CURRENT`) hits
    /// `ERROR_INVALID_PARAMETER`/87 as a direct
    /// `SDC_USE_SUPPLIED_DISPLAY_CONFIG | SDC_APPLY` payload. Instead
    /// [`Self::restore_topology`] takes a FRESH [`Self::query_all_topology`]
    /// snapshot as its apply payload and consults this saved snapshot only as
    /// a "what was active, where, and with what mode" reference for
    /// reactivating the physical path(s) — see its doc comment.
    saved_topology: Option<(Vec<DISPLAYCONFIG_PATH_INFO>, Vec<DISPLAYCONFIG_MODE_INFO>)>,

    /// GDI device name of the virtual monitor once it's enabled and Windows
    /// has assigned it a `\\.\DISPLAYn` slot. Filled in by
    /// `activate_for_stream`, used by capture re-hook (see module docs) and
    /// by `deactivate_after_stream`.
    active_device_name: Option<String>,

    /// `(width, height)` requested by [`activate_for_stream`], cleared by
    /// [`deactivate_after_stream`]. Lets the steady-state DXGI rebind (in
    /// lib.rs's `run()`) pass an `expected_size` to
    /// [`crate::capture::DesktopCapturer::rebind`] while a stream is active,
    /// so a transient post-CCD-apply 800x600 dip (see
    /// [`wait_for_display_resolution`]) gets retried instead of latched onto.
    active_resolution: Option<(u32, u32)>,

    /// Set when the VDD is left active but idle — client disconnected without
    /// `/cancel` (the common "just quit Moonlight" flow), so `activate_for_stream`
    /// suspended rather than tore down, to make `/resume` fast (see lib.rs's
    /// disconnect-handling comment). `None` while streaming or fully torn down.
    /// Cleared by [`Self::activate_for_stream`] (a new/resumed session starts) and
    /// [`Self::deactivate_after_stream`] (fully torn down either way). Read by
    /// [`Self::suspended_idle_secs`], which lib.rs polls in its idle loop to
    /// auto-teardown a suspended VDD after `[stream] idle_teardown_secs` of no
    /// reconnect — closing the "ghost monitor left running indefinitely" gap.
    suspended_since: Option<Instant>,
    /// The boot found the VDD left enabled on the sign-in screen, where
    /// SetDisplayConfig is refused (error 5) for every identity. The device was
    /// parked (a PnP operation, which IS allowed there), but the physical mode
    /// and the CCD database still need the interactive desktop. The Worker
    /// loop calls [`Self::finish_deferred_boot_heal`] once it is back.
    boot_heal_pending: bool,
}

impl VirtualDisplay {
    pub fn new() -> Self {
        // ALWAYS anchored to the exe's own directory — never the CWD. When
        // launched by Task Scheduler / SCM the CWD is C:\Windows\System32, so
        // any relative path here would silently point the driver search at
        // System32. The relative fallback below only fires if the OS cannot
        // even report our own exe path (effectively never) — and it screams
        // in the log if it does.
        let install_dir = std::env::current_exe()
            .ok()
            .and_then(|p| p.parent().map(|d| d.join("VirtualDisplayDriver")))
            .unwrap_or_else(|| {
                eprintln!("❌ current_exe() failed — falling back to CWD-relative 'VirtualDisplayDriver' \
                    (WILL be wrong under Task Scheduler/SCM, where CWD=System32)");
                PathBuf::from("VirtualDisplayDriver")
            });

        Self {
            install_dir,
            active: false,
            saved_topology: None,
            active_device_name: None,
            active_resolution: None,
            suspended_since: None,
            boot_heal_pending: false,
        }
    }

    // -------------------------------------------------------------
    // Detection
    // -------------------------------------------------------------

    /// Is the MttVDD driver/devnode present at all (enabled OR disabled)?
    ///
    /// Enumerates `GUID_DEVCLASS_DISPLAY` via `SetupDiGetClassDevsW` +
    /// `SetupDiEnumDeviceInfo`, calling `SetupDiGetDeviceInstanceIdW` on each
    /// result and looking for an instance id starting with `ROOT\MTTVDD`
    /// (case-insensitive — matches [`VDD_HARDWARE_ID`]).
    pub fn is_installed(&self) -> bool {
        Self::find_devnode().is_some()
    }

    /// Is the devnode currently enabled (i.e. presenting a monitor to
    /// Windows right now)?
    ///
    /// Resolves the `DEVINST` via [`find_devnode`] then calls
    /// `CM_Get_DevNode_Status`. Treated as "enabled" unless the devnode's
    /// problem code is specifically `CM_PROB_DISABLED` — any other problem
    /// (or none) means the devnode is active in the tree, just possibly
    /// malfunctioning, which is still "enabled" from our orchestration
    /// standpoint (a disable/enable cycle would still be meaningful).
    pub fn is_enabled(&self) -> bool {
        Self::devnode_enabled()
    }

    /// [`Self::is_enabled`] without an instance, for the Master's shutdown
    /// backstop ([`Self::park_at_system_shutdown`]).
    fn devnode_enabled() -> bool {
        let Some(devinst) = Self::find_devnode() else {
            return false;
        };

        let mut status = CM_DEVNODE_STATUS_FLAGS(0);
        let mut problem = CM_PROB(0);
        let cr = unsafe { CM_Get_DevNode_Status(&mut status, &mut problem, devinst, 0) };

        cr == CR_SUCCESS && problem != CM_PROB_DISABLED
    }

    /// Enumerates display-class devnodes and returns the `DEVINST` of the
    /// first one whose device instance id starts with `ROOT\MTTVDD`
    /// (case-insensitive), or `None` if the driver isn't installed.
    fn find_devnode() -> Option<u32> {
        let (hdevinfo, devinfo_data) = Self::open_devnode().ok()??;
        let devinst = devinfo_data.DevInst;
        unsafe {
            let _ = SetupDiDestroyDeviceInfoList(hdevinfo);
        }
        Some(devinst)
    }

    /// Opens a fresh `SetupDiGetClassDevsW(GUID_DEVCLASS_DISPLAY,
    /// DIGCF_PRESENT)` device-info set and returns it together with the
    /// `SP_DEVINFO_DATA` of the entry whose `SPDRP_HARDWAREID` contains
    /// [`VDD_HARDWARE_ID`] (case-insensitive), or `None` if no such entry
    /// exists.
    ///
    /// The caller takes ownership of the returned `HDEVINFO` and MUST pass it
    /// to `SetupDiDestroyDeviceInfoList` once done — used both by
    /// [`find_devnode`] (which destroys it immediately) and
    /// [`set_enabled_native`] (which needs the live handle + `SP_DEVINFO_DATA`
    /// together to call `SetupDiSetClassInstallParamsW`/
    /// `SetupDiCallClassInstaller`).
    fn open_devnode() -> windows::core::Result<Option<(HDEVINFO, SP_DEVINFO_DATA)>> {
        unsafe {
            let hdevinfo = SetupDiGetClassDevsW(
                Some(&GUID_DEVCLASS_DISPLAY),
                PCWSTR::null(),
                HWND(std::ptr::null_mut()),
                DIGCF_PRESENT,
            )?;

            let mut index = 0u32;
            loop {
                let mut devinfo_data = SP_DEVINFO_DATA {
                    cbSize: std::mem::size_of::<SP_DEVINFO_DATA>() as u32,
                    ..Default::default()
                };
                if SetupDiEnumDeviceInfo(hdevinfo, index, &mut devinfo_data).is_err() {
                    let _ = SetupDiDestroyDeviceInfoList(hdevinfo);
                    return Ok(None);
                }

                // Root-enumerated devices get an instance id like
                // `ROOT\DISPLAY\0001` — the `Root\MttVDD` hardware id only
                // shows up in the SPDRP_HARDWAREID property (a REG_MULTI_SZ:
                // multiple null-terminated strings, double-null terminated),
                // not the instance id.
                let mut buf = [0u8; 512];
                if SetupDiGetDeviceRegistryPropertyW(hdevinfo, &devinfo_data, SPDRP_HARDWAREID, None, Some(&mut buf), None).is_ok()
                    && Self::multi_sz_contains(&buf, VDD_HARDWARE_ID)
                {
                    return Ok(Some((hdevinfo, devinfo_data)));
                }

                index += 1;
            }
        }
    }

    /// Interprets `buf` as a `REG_MULTI_SZ` (UTF-16LE, sequence of
    /// null-terminated strings, terminated by an additional empty string /
    /// double null) and checks whether any entry case-insensitively equals
    /// `target`.
    fn multi_sz_contains(buf: &[u8], target: &str) -> bool {
        let u16s: Vec<u16> = buf.chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]])).collect();
        u16s.split(|&c| c == 0)
            .filter(|s| !s.is_empty())
            .any(|s| String::from_utf16_lossy(s).eq_ignore_ascii_case(target))
    }

    /// One-shot environment dump for VDD mount failures. Printed whenever the
    /// virtual display cannot be enabled/found so the installed `nova.log`
    /// shows exactly WHICH prerequisite is missing (devnode absent because the
    /// installer's `--install-vdd` step failed, driver package files missing next to
    /// the exe, VDDPATH registry unset, unelevated token, …) instead of a
    /// single silent one-liner.
    pub fn log_vdd_diagnostics(&self) {
        println!("🔎 ── VDD environment diagnostics ─────────────────────────");
        match std::env::current_exe() {
            Ok(p) => println!("   exe             : {}", p.display()),
            Err(e) => println!("   exe             : ❌ current_exe() failed: {e}"),
        }
        println!("   cwd             : {}  (informational — Nova never uses relative paths)",
            std::env::current_dir().map(|p| p.display().to_string()).unwrap_or_else(|_| "<unknown>".into()));
        println!("   install_dir     : {}{}", self.install_dir.display(),
            if self.install_dir.is_dir() { "" } else { "  ❌ DIRECTORY MISSING" });

        let inf = Self::find_file_where(&self.install_dir, VDD_INF_NAME, 6, &Self::inf_matches_host_arch);
        match &inf {
            Some(p) => println!("   MttVDD.inf      : ✅ {} (host arch)", p.display()),
            None => println!("   MttVDD.inf      : ❌ no host-arch INF under install_dir"),
        }
        let settings = self.vdd_settings_path();
        println!("   vdd_settings.xml: {}  {}", settings.display(),
            if settings.exists() { "✅" } else { "❌ MISSING" });
        match Self::read_vddpath_registry() {
            Some(p) => println!("   VDDPATH (HKLM)  : {}", p.display()),
            None => println!("   VDDPATH (HKLM)  : ❌ not set — MttVDD.dll will fall back to C:\\VirtualDisplayDriver"),
        }
        println!("   elevated        : {}",
            if unsafe { windows::Win32::UI::Shell::IsUserAnAdmin() }.as_bool() { "✅ yes" }
            else { "❌ NO — SetupAPI enable/disable will fail (start via NovaServerBoot task or 'Run as administrator')" });

        match Self::find_devnode() {
            Some(devinst) => unsafe {
                let mut status = CM_DEVNODE_STATUS_FLAGS(0);
                let mut problem = CM_PROB(0);
                if CM_Get_DevNode_Status(&mut status, &mut problem, devinst, 0) == CR_SUCCESS {
                    let state = match problem {
                        p if p == CM_PROB(0) => "running".to_string(),
                        CM_PROB_DISABLED => "disabled (normal dormant state — enable should succeed)".to_string(),
                        p => format!("problem code {} — check Device Manager", p.0),
                    };
                    println!("   Root\\MttVDD     : ✅ devnode present, {}", state);
                } else {
                    println!("   Root\\MttVDD     : ⚠️ devnode enumerated but CM status query failed");
                }
            },
            None => println!("   Root\\MttVDD     : ❌ DEVNODE NOT PRESENT — the driver was never installed on \
                this machine. The Inno installer's '--install-vdd' [Run] step failed or was skipped \
                (check %TEMP%\\Setup Log*.txt on this machine), and Nova's own bootstrap could not repair it."),
        }
        println!("🔎 ───────────────────────────────────────────────────────");
    }

    // -------------------------------------------------------------
    // Install
    // -------------------------------------------------------------

    /// Ensures the driver is installed, downloading + installing it if not.
    ///
    /// Steps:
    ///   1. `is_installed()` — early return if already present.
    ///   2. [`download_release_package`] if `install_dir` doesn't already
    ///      contain `MttVDD.inf` (cache across runs — don't re-download every
    ///      launch).
    ///   3. [`install_driver`] in-process when elevated, otherwise
    ///      `nova-server.exe --install-vdd` via [`run_elevated_self`] — the
    ///      one step that needs admin, and at most one UAC prompt.
    ///   4. Re-check `is_installed()` and surface a clear error if the
    ///      elevated step was cancelled/failed (e.g. user clicked "No" on
    ///      UAC) — the caller (App 5 launch handler) should report this back
    ///      rather than silently falling back to the physical desktop.
    pub fn ensure_installed(&mut self) -> Result<(), String> {
        let devnode_installed = self.is_installed();
        if devnode_installed && self.vdd_settings_path().exists() {
            return Ok(());
        }

        let mut inf_path = Self::find_file_where(&self.install_dir, VDD_INF_NAME, 6, &Self::inf_matches_host_arch);
        if inf_path.is_none() {
            self.download_release_package()?;
            inf_path = Self::find_file_where(&self.install_dir, VDD_INF_NAME, 6, &Self::inf_matches_host_arch);
        }

        // The devnode (Root\MttVDD) is already present from a previous run —
        // download_release_package() above only needed to (re-)stage
        // install_dir\Dependencies\vdd_settings.xml for configure_mode(),
        // not to reinstall the driver.
        if devnode_installed {
            return if self.vdd_settings_path().exists() {
                println!("✅ Virtual Display Driver already installed — staged Dependencies assets under {}", self.install_dir.display());
                Ok(())
            } else {
                Err(format!(
                    "{} still not found after staging — check the release package layout",
                    self.vdd_settings_path().display()
                ))
            };
        }

        let inf_path = inf_path.ok_or_else(|| {
            format!(
                "no {} for arch {} found under {} after extraction — check the release package layout",
                VDD_INF_NAME,
                std::env::consts::ARCH,
                self.install_dir.display()
            )
        })?;

        if unsafe { windows::Win32::UI::Shell::IsUserAnAdmin() }.as_bool() {
            Self::install_driver(&inf_path)?;
        } else {
            // `--install-vdd` finds the same INF: it searches this install_dir.
            self.run_elevated_self(&["--install-vdd"])?;
        }

        if self.is_installed() {
            println!("✅ Virtual Display Driver installed (Root\\MttVDD)");
            Ok(())
        } else {
            Err("driver install completed but Root\\MttVDD still isn't present — the UAC prompt may have been declined".to_string())
        }
    }

    /// Downloads the signed driver package and extracts it into
    /// `install_dir`. Same pattern as
    /// `app_launcher::download_and_extract_retroarch`:
    ///   - `powershell -Command Invoke-WebRequest -Uri <VDD_RELEASE_ZIP_URL>
    ///     -OutFile <install_dir>\vdd.zip`
    ///   - extract via `tar -xf` (bsdtar handles .zip too, no 7z needed)
    ///   - leaves `install_dir\SignedDrivers\...\MttVDD.inf` and
    ///     `install_dir\Dependencies\vdd_settings.xml` in place for
    ///     [`ensure_installed`] to find via [`find_file_where`]. (The upstream zip
    ///     also carries a devcon.exe; Nova never runs it.)
    fn download_release_package(&self) -> Result<(), String> {
        std::fs::create_dir_all(&self.install_dir)
            .map_err(|e| format!("failed to create {}: {e}", self.install_dir.display()))?;

        let archive_path = self.install_dir.join("vdd.zip");

        println!("📦 Virtual Display Driver not found — downloading {}", VDD_RELEASE_ZIP_URL);
        let download_ps = format!(
            "$ProgressPreference='SilentlyContinue'; Invoke-WebRequest -Uri '{url}' -OutFile '{archive}'",
            url = VDD_RELEASE_ZIP_URL,
            archive = archive_path.display(),
        );
        let status = Command::new("powershell")
            .args(["-NoProfile", "-Command", &download_ps])
            .status()
            .map_err(|e| format!("failed to spawn powershell for VDD download: {e}"))?;
        if !status.success() {
            return Err(format!("VDD download failed (powershell exit {:?})", status.code()));
        }

        // bsdtar (built into Windows 10 1803+) can read .zip archives, same
        // as the RetroArch 7z extraction path.
        let extracted = Command::new("tar")
            .args(["-xf", &archive_path.to_string_lossy(), "-C", &self.install_dir.to_string_lossy()])
            .status()
            .map(|s| s.success())
            .unwrap_or(false);

        let _ = std::fs::remove_file(&archive_path);

        if extracted {
            Ok(())
        } else {
            Err(format!(
                "could not extract {} — install 7-Zip (https://www.7-zip.org/) or extract it into {} manually",
                archive_path.display(),
                self.install_dir.display(),
            ))
        }
    }

    /// Searches `dir` (up to `max_depth` levels deep) for a file named
    /// `name` (case-insensitive) that `accept` approves, returning its path if
    /// found. Mirrors `app_launcher::find_retroarch_exe` — the release zip's
    /// internal folder layout isn't assumed. The search continues past
    /// name-matching-but-rejected candidates (e.g. an `MttVDD.inf` for the
    /// wrong CPU architecture) instead of stopping at the first one.
    fn find_file_where(dir: &Path, name: &str, max_depth: u32, accept: &dyn Fn(&Path) -> bool) -> Option<PathBuf> {
        if max_depth == 0 {
            return None;
        }
        let mut subdirs = Vec::new();
        for entry in std::fs::read_dir(dir).ok()?.flatten() {
            let path = entry.path();
            if path.is_dir() {
                subdirs.push(path);
            } else if path
                .file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| n.eq_ignore_ascii_case(name))
                && accept(&path)
            {
                return Some(path);
            }
        }
        subdirs.into_iter().find_map(|sub| Self::find_file_where(&sub, name, max_depth - 1, accept))
    }

    /// Does `inf_path` contain a `[Standard.NT<arch>]` section matching the
    /// CPU architecture this binary was built for? Release packages (like
    /// the local `C:\VDD.Control.25.7.23` reference) ship one `MttVDD.inf`
    /// per architecture (`x86\VDD\MttVDD.inf` → `NTamd64`, `ARM64\VDD\MttVDD.inf`
    /// → `NTARM64`) — the wrong one fails to install (no matching
    /// `[Standard.NT<arch>]` section) before any UAC prompt is meaningful.
    ///
    /// INF files here are UTF-16LE; this checks for the tag's bytes in both
    /// UTF-16LE and plain ASCII form so it works regardless of encoding.
    fn inf_matches_host_arch(inf_path: &Path) -> bool {
        let tag = match std::env::consts::ARCH {
            "x86_64" => "NTamd64",
            "aarch64" => "NTARM64",
            "x86" => "NTx86",
            _ => return false,
        };
        let Ok(bytes) = std::fs::read(inf_path) else {
            return false;
        };
        let ascii = tag.as_bytes();
        let utf16le: Vec<u8> = tag.encode_utf16().flat_map(|c| c.to_le_bytes()).collect();
        Self::bytes_contain_ignore_case(&bytes, ascii) || Self::bytes_contain_ignore_case(&bytes, &utf16le)
    }

    fn bytes_contain_ignore_case(haystack: &[u8], needle: &[u8]) -> bool {
        !needle.is_empty()
            && haystack.len() >= needle.len()
            && haystack.windows(needle.len()).any(|w| w.eq_ignore_ascii_case(needle))
    }

    /// Re-runs this executable with `args`, elevated via a single UAC prompt.
    ///
    /// `Start-Process -Verb RunAs -Wait -PassThru` so (a) Nova doesn't
    /// proceed until the elevated child has actually finished, and (b) the
    /// child's exit code is propagated as the launched powershell's exit
    /// code — a UAC decline surfaces as a non-zero exit just the same as a
    /// failed install.
    ///
    /// Used by [`ensure_installed`] when Nova itself is not elevated; every
    /// device-tree mutation requires admin.
    fn run_elevated_self(&self, args: &[&str]) -> Result<(), String> {
        let exe = std::env::current_exe().map_err(|e| format!("current_exe(): {e}"))?;
        let arg_list = args
            .iter()
            .map(|a| format!("'{}'", a.replace('\'', "''")))
            .collect::<Vec<_>>()
            .join(",");

        let ps = format!(
            "$p = Start-Process -FilePath '{exe}' -ArgumentList {args} -Verb RunAs -Wait -PassThru; exit $p.ExitCode",
            exe = exe.display().to_string().replace('\'', "''"),
            args = arg_list,
        );

        println!("🔐 Requesting elevation: nova-server {}", args.join(" "));
        let status = Command::new("powershell")
            .args(["-NoProfile", "-Command", &ps])
            .status()
            .map_err(|e| format!("failed to spawn powershell for elevation: {e}"))?;

        if status.success() {
            Ok(())
        } else {
            Err(format!("elevated `nova-server {}` failed or was cancelled (exit {:?})", args.join(" "), status.code()))
        }
    }

    // -------------------------------------------------------------
    // Driver install / removal — native SetupAPI (no devcon.exe)
    // -------------------------------------------------------------
    //
    // `devcon.exe` is Microsoft's tool, not ours to redistribute, so Nova does
    // the two things the installer needed from it itself, with the same
    // SetupAPI calls devcon makes internally. `pnputil` is not a substitute:
    // it stages and binds a driver, but cannot CREATE a root-enumerated device
    // on Windows 10, and `Root\MttVDD` has no hardware to bind to otherwise.

    /// The host-architecture `MttVDD.inf` in the driver package beside the
    /// exe (`<exe_dir>\VirtualDisplayDriver\…`), if one is there.
    pub fn bundled_inf(&self) -> Option<PathBuf> {
        Self::find_file_where(&self.install_dir, VDD_INF_NAME, 6, &Self::inf_matches_host_arch)
    }

    /// Installs or updates the virtual display driver from `inf_path` — what
    /// `devcon install <inf> Root\MttVDD` did. Returns whether Windows asked
    /// for a restart.
    ///
    /// 1. If no `Root\MttVDD` device exists, create one: a root-enumerated
    ///    devnode of the INF's class carrying that hardware ID
    ///    (`DIF_REGISTERDEVICE`).
    /// 2. `UpdateDriverForPlugAndPlayDevicesW` stages the INF in the driver
    ///    store and binds it to every device with the hardware ID.
    ///
    /// Unlike devcon, step 1 is skipped when the device already exists, so a
    /// reinstall or upgrade updates the one virtual display instead of adding
    /// a second. If step 2 fails, a device created by step 1 is removed again,
    /// so a failed install leaves nothing half-installed behind.
    pub fn install_driver(inf_path: &Path) -> Result<bool, String> {
        let inf_abs = if inf_path.is_absolute() {
            inf_path.to_path_buf()
        } else {
            std::env::current_dir().map_err(|e| format!("current_dir(): {e}"))?.join(inf_path)
        };
        if !inf_abs.is_file() {
            return Err(format!("{} does not exist", inf_abs.display()));
        }
        let inf_w = wide(&inf_abs.to_string_lossy());
        let hwid_w = wide(VDD_HARDWARE_ID);

        let mut existing = 0u32;
        Self::for_each_vdd_device(|_, _| existing += 1)?;
        let created = existing == 0;
        if created {
            Self::create_root_devnode(&inf_w)?;
            println!("   created the {VDD_HARDWARE_ID} device");
        } else {
            println!("   {VDD_HARDWARE_ID} device already exists ({existing}) — updating its driver");
        }

        let mut reboot = windows::Win32::Foundation::BOOL(0);
        let result = unsafe {
            UpdateDriverForPlugAndPlayDevicesW(
                None,
                PCWSTR(hwid_w.as_ptr()),
                PCWSTR(inf_w.as_ptr()),
                INSTALLFLAG_FORCE,
                Some(&mut reboot),
            )
        };
        if let Err(e) = result {
            if created {
                let _ = Self::remove_driver_devices();
            }
            return Err(format!("UpdateDriverForPlugAndPlayDevices({}): {e}", inf_abs.display()));
        }
        Ok(reboot.as_bool())
    }

    /// Creates the root-enumerated `Root\MttVDD` devnode, of the class the
    /// INF declares (Display), with no driver bound yet.
    fn create_root_devnode(inf_w: &[u16]) -> Result<(), String> {
        unsafe {
            let mut class_guid = GUID::zeroed();
            let mut class_name = [0u16; MAX_CLASS_NAME_LEN as usize];
            SetupDiGetINFClassW(PCWSTR(inf_w.as_ptr()), &mut class_guid, &mut class_name, None)
                .map_err(|e| format!("SetupDiGetINFClass: {e}"))?;

            let hdevinfo = SetupDiCreateDeviceInfoList(Some(&class_guid), None)
                .map_err(|e| format!("SetupDiCreateDeviceInfoList: {e}"))?;
            let mut devinfo_data = SP_DEVINFO_DATA {
                cbSize: std::mem::size_of::<SP_DEVINFO_DATA>() as u32,
                ..Default::default()
            };
            // SPDRP_HARDWAREID is a REG_MULTI_SZ: the ID, then an empty string.
            let hwid_multi_sz: Vec<u8> = VDD_HARDWARE_ID
                .encode_utf16()
                .chain([0u16, 0u16])
                .flat_map(|c| c.to_le_bytes())
                .collect();

            let result = SetupDiCreateDeviceInfoW(
                hdevinfo,
                PCWSTR(class_name.as_ptr()),
                &class_guid,
                PCWSTR::null(),
                None,
                DICD_GENERATE_ID,
                Some(&mut devinfo_data),
            )
            .and_then(|()| SetupDiSetDeviceRegistryPropertyW(hdevinfo, &mut devinfo_data, SPDRP_HARDWAREID, Some(&hwid_multi_sz)))
            .and_then(|()| SetupDiCallClassInstaller(DIF_REGISTERDEVICE, hdevinfo, Some(&devinfo_data)));

            // An element that never reached DIF_REGISTERDEVICE is discarded
            // with the list, so a failure above leaves no device behind.
            let _ = SetupDiDestroyDeviceInfoList(hdevinfo);
            result.map_err(|e| format!("creating the {VDD_HARDWARE_ID} device: {e}"))
        }
    }

    /// Removes every `Root\MttVDD` device, present or not — what
    /// `devcon remove Root\MttVDD` did. The driver package stays in the driver
    /// store, exactly as it did with devcon. Returns how many were removed.
    pub fn remove_driver_devices() -> Result<u32, String> {
        let mut removed = 0u32;
        let mut failures = Vec::new();
        Self::for_each_vdd_device(|hdevinfo, devinfo_data| match Self::dif_remove(hdevinfo, devinfo_data) {
            Ok(()) => removed += 1,
            Err(e) => failures.push(e.to_string()),
        })?;
        if failures.is_empty() {
            Ok(removed)
        } else {
            Err(format!("removed {removed}, failed to remove {}: {}", failures.len(), failures.join("; ")))
        }
    }

    /// Calls `f` for every device of any class, present or not, whose
    /// hardware ID is [`VDD_HARDWARE_ID`].
    fn for_each_vdd_device(mut f: impl FnMut(HDEVINFO, &SP_DEVINFO_DATA)) -> Result<(), String> {
        unsafe {
            // DIGCF_ALLCLASSES without DIGCF_PRESENT: also finds a devnode
            // whose driver failed to start, which removal must not miss.
            let hdevinfo = SetupDiGetClassDevsW(None, PCWSTR::null(), None, DIGCF_ALLCLASSES)
                .map_err(|e| format!("SetupDiGetClassDevs(all classes): {e}"))?;
            let mut index = 0u32;
            loop {
                let mut devinfo_data = SP_DEVINFO_DATA {
                    cbSize: std::mem::size_of::<SP_DEVINFO_DATA>() as u32,
                    ..Default::default()
                };
                if SetupDiEnumDeviceInfo(hdevinfo, index, &mut devinfo_data).is_err() {
                    break; // ERROR_NO_MORE_ITEMS
                }
                index += 1;
                let mut buf = [0u8; 1024];
                if SetupDiGetDeviceRegistryPropertyW(hdevinfo, &devinfo_data, SPDRP_HARDWAREID, None, Some(&mut buf), None).is_ok()
                    && Self::multi_sz_contains(&buf, VDD_HARDWARE_ID)
                {
                    f(hdevinfo, &devinfo_data);
                }
            }
            let _ = SetupDiDestroyDeviceInfoList(hdevinfo);
            Ok(())
        }
    }

    /// `DIF_REMOVE` with global scope: removes the devnode from the system.
    fn dif_remove(hdevinfo: HDEVINFO, devinfo_data: &SP_DEVINFO_DATA) -> windows::core::Result<()> {
        let mut params = SP_REMOVEDEVICE_PARAMS {
            ClassInstallHeader: SP_CLASSINSTALL_HEADER {
                cbSize: std::mem::size_of::<SP_CLASSINSTALL_HEADER>() as u32,
                InstallFunction: DIF_REMOVE,
            },
            Scope: DI_REMOVEDEVICE_GLOBAL,
            HwProfile: 0,
        };
        unsafe {
            SetupDiSetClassInstallParamsW(
                hdevinfo,
                Some(devinfo_data),
                Some(&mut params.ClassInstallHeader as *mut SP_CLASSINSTALL_HEADER as *const SP_CLASSINSTALL_HEADER),
                std::mem::size_of::<SP_REMOVEDEVICE_PARAMS>() as u32,
            )
            .and_then(|()| SetupDiCallClassInstaller(DIF_REMOVE, hdevinfo, Some(devinfo_data)))
        }
    }

    // -------------------------------------------------------------
    // Resolution / refresh rate configuration
    // -------------------------------------------------------------

    /// Makes the driver advertise (and, once enabled, present) a mode
    /// matching the Moonlight client's negotiated `width x height @
    /// refresh_hz`.
    ///
    /// The MttVDD driver reads its mode table from `vdd_settings.xml`
    /// (`<resolutions><resolution><width>/<height>/<refresh_rate></resolution>`,
    /// see C:\VDD.Control.25.7.23\Dependencies\vdd_settings.xml for the
    /// schema) and its global refresh-rate list from
    /// `<global><g_refresh_rate>`.
    ///
    /// Steps:
    ///   1. [`vdd_settings_path`] — locate the live settings file (Nova's own
    ///      copy under `install_dir\Dependencies`, or wherever
    ///      [`VDD_REGISTRY_VALUE`] already points).
    ///   2. [`patch_vdd_settings_xml`] — insert a `<resolution>` entry for
    ///      `(width, height, refresh_hz)` if not already present (avoid
    ///      growing the file unbounded across repeated client connections
    ///      with the same mode), and ensure `refresh_hz` is in the
    ///      `<global><g_refresh_rate>` list.
    ///   3. [`ensure_vddpath_registry`] — point `VDDPATH` at the directory
    ///      containing that file, so MttVDD.dll actually reads it instead of
    ///      its built-in fallback table.
    ///
    /// The driver only re-reads this file/registry value on devnode
    /// (re)start, so [`activate_for_stream`] must call this BEFORE
    /// [`set_enabled`], or cycle (disable+enable) the devnode if it was
    /// already enabled.
    pub fn configure_mode(&self, width: u32, height: u32, refresh_hz: u32) -> Result<(), String> {
        println!("🖥️  Configuring VDD target topology to: {width}x{height}@{refresh_hz}Hz");

        let settings_path = self.vdd_settings_path();
        if !settings_path.exists() {
            return Err(format!(
                "{} not found — run ensure_installed() first",
                settings_path.display()
            ));
        }
        let settings_dir = settings_path
            .parent()
            .ok_or_else(|| format!("{} has no parent directory", settings_path.display()))?
            .to_path_buf();

        let changed = Self::patch_vdd_settings_xml(&settings_path, width, height, refresh_hz)?;
        if changed {
            println!("📝 vdd_settings.xml updated with {width}x{height}@{refresh_hz}Hz ({})", settings_path.display());
        } else {
            println!("✅ vdd_settings.xml already advertises {width}x{height}@{refresh_hz}Hz ({})", settings_path.display());
        }

        self.ensure_vddpath_registry(&settings_dir)?;

        Ok(())
    }

    /// Locates the `vdd_settings.xml` the installed driver should read at
    /// runtime.
    ///
    /// MttVDD.dll opens `HKLM\SOFTWARE\MikeTheTech\VirtualDisplayDriver`
    /// (`VDD_REGISTRY_KEY`) and reads its `VDDPATH` (`VDD_REGISTRY_VALUE`)
    /// string value for the settings directory, falling back to
    /// `C:\VirtualDisplayDriver\` / `C:\IddSampleDriver\` if absent —
    /// confirmed via strings extracted from the installed `MttVDD.dll` and
    /// `VDD Control.exe`. Neither the registry key nor either fallback
    /// directory exists on this dev box, so:
    ///   - if `VDDPATH` is already set AND `<VDDPATH>\vdd_settings.xml`
    ///     exists, use that (don't fight a manually-configured install);
    ///   - otherwise use Nova's own bundled copy at
    ///     `install_dir\Dependencies\vdd_settings.xml` (extracted by
    ///     [`ensure_installed`]) and have [`ensure_vddpath_registry`] point
    ///     `VDDPATH` there.
    fn vdd_settings_path(&self) -> PathBuf {
        if let Some(dir) = Self::read_vddpath_registry() {
            let candidate = dir.join("vdd_settings.xml");
            if candidate.exists() {
                return candidate;
            }
        }
        self.install_dir.join("Dependencies").join("vdd_settings.xml")
    }

    /// Reads `HKLM\SOFTWARE\MikeTheTech\VirtualDisplayDriver\VDDPATH`
    /// (REG_SZ). Returns `None` if the key/value doesn't exist (e.g. the
    /// driver hasn't been pointed anywhere yet and is running on its
    /// built-in fallback table) — a plain read, no elevation needed.
    fn read_vddpath_registry() -> Option<PathBuf> {
        unsafe {
            let key_path: Vec<u16> = VDD_REGISTRY_KEY.encode_utf16().chain(std::iter::once(0)).collect();
            let mut hkey = HKEY(std::ptr::null_mut());
            if RegOpenKeyExW(HKEY_LOCAL_MACHINE, PCWSTR(key_path.as_ptr()), 0, KEY_READ, &mut hkey).0 != 0 {
                return None;
            }

            let value_name: Vec<u16> = VDD_REGISTRY_VALUE.encode_utf16().chain(std::iter::once(0)).collect();
            let mut buf = [0u8; 1024];
            let mut buf_len = buf.len() as u32;
            let mut value_type = REG_VALUE_TYPE(0);
            let status = RegQueryValueExW(hkey, PCWSTR(value_name.as_ptr()), None, Some(&mut value_type), Some(buf.as_mut_ptr()), Some(&mut buf_len));
            let _ = RegCloseKey(hkey);

            if status.0 != 0 || value_type != REG_SZ || buf_len < 2 {
                return None;
            }

            let u16s: Vec<u16> = buf[..buf_len as usize].chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]])).collect();
            let s = String::from_utf16_lossy(&u16s).trim_end_matches('\0').to_string();
            if s.is_empty() {
                None
            } else {
                Some(PathBuf::from(s))
            }
        }
    }

    /// Ensures `HKLM\SOFTWARE\MikeTheTech\VirtualDisplayDriver\VDDPATH`
    /// points at `dir` (the directory holding the `vdd_settings.xml` that
    /// [`configure_mode`] just patched). No-ops if it's already set
    /// correctly.
    ///
    /// **Primary path**: `RegCreateKeyExW` + `RegSetValueExW` directly — works
    /// if Nova is already running elevated.
    ///
    /// **Fallback path**: on `ERROR_ACCESS_DENIED`, same dual-layer pattern as
    /// [`set_enabled`] — shell out to an elevated `reg.exe add` via
    /// [`run_elevated_self`]'s `Start-Process -Verb RunAs` idiom (single UAC
    /// prompt).
    fn ensure_vddpath_registry(&self, dir: &Path) -> Result<(), String> {
        let dir_str = dir.to_string_lossy().to_string();

        if let Some(current) = Self::read_vddpath_registry() {
            if current.to_string_lossy().eq_ignore_ascii_case(&dir_str) {
                return Ok(());
            }
        }

        match Self::write_vddpath_registry_native(&dir_str) {
            Ok(()) => {
                println!("✅ VDDPATH registry value set to {dir_str}");
                Ok(())
            }
            Err(e) if e.code() == HRESULT::from_win32(ERROR_ACCESS_DENIED.0) => {
                println!("🔐 Native VDDPATH registry write requires elevation — falling back to reg.exe");
                self.run_elevated_reg_set_vddpath(&dir_str)
            }
            Err(e) => Err(format!("failed to write VDDPATH registry value: {e}")),
        }
    }

    /// Does the actual `RegCreateKeyExW`/`RegSetValueExW` for
    /// [`ensure_vddpath_registry`]. Returns `Err` (commonly
    /// `ERROR_ACCESS_DENIED` when unelevated) on failure.
    fn write_vddpath_registry_native(dir: &str) -> windows::core::Result<()> {
        unsafe {
            let key_path: Vec<u16> = VDD_REGISTRY_KEY.encode_utf16().chain(std::iter::once(0)).collect();
            let mut hkey = HKEY(std::ptr::null_mut());
            let status = RegCreateKeyExW(
                HKEY_LOCAL_MACHINE,
                PCWSTR(key_path.as_ptr()),
                0,
                PCWSTR::null(),
                REG_OPTION_NON_VOLATILE,
                KEY_SET_VALUE,
                None,
                &mut hkey,
                None,
            );
            if status.0 != 0 {
                return Err(HRESULT::from_win32(status.0).into());
            }

            let value_name: Vec<u16> = VDD_REGISTRY_VALUE.encode_utf16().chain(std::iter::once(0)).collect();
            let data: Vec<u8> = dir.encode_utf16().chain(std::iter::once(0)).flat_map(|c| c.to_le_bytes()).collect();
            let status = RegSetValueExW(hkey, PCWSTR(value_name.as_ptr()), 0, REG_SZ, Some(&data));
            let _ = RegCloseKey(hkey);

            if status.0 != 0 {
                return Err(HRESULT::from_win32(status.0).into());
            }
            Ok(())
        }
    }

    /// Elevated fallback for [`ensure_vddpath_registry`]: `reg.exe add
    /// HKLM\<VDD_REGISTRY_KEY> /v VDDPATH /t REG_SZ /d <dir> /f`, via the same
    /// `Start-Process -Verb RunAs -Wait -PassThru` idiom as
    /// [`run_elevated_self`] (single UAC prompt, real exit code
    /// propagated).
    fn run_elevated_reg_set_vddpath(&self, dir: &str) -> Result<(), String> {
        let args = [
            "add",
            &format!(r"HKLM\{VDD_REGISTRY_KEY}"),
            "/v",
            VDD_REGISTRY_VALUE,
            "/t",
            "REG_SZ",
            "/d",
            dir,
            "/f",
        ];
        let arg_list = args
            .iter()
            .map(|a| format!("'{}'", a.replace('\'', "''")))
            .collect::<Vec<_>>()
            .join(",");

        let ps = format!(
            "$p = Start-Process -FilePath 'reg.exe' -ArgumentList {args} -Verb RunAs -Wait -PassThru; exit $p.ExitCode",
            args = arg_list,
        );

        println!("🔐 Requesting elevation: reg {}", args.join(" "));
        let status = Command::new("powershell")
            .args(["-NoProfile", "-Command", &ps])
            .status()
            .map_err(|e| format!("failed to spawn powershell for elevated reg.exe: {e}"))?;

        if status.success() {
            Ok(())
        } else {
            Err(format!("elevated `reg {}` failed or was cancelled (exit {:?})", args.join(" "), status.code()))
        }
    }

    /// Parses `path`, inserts a `<resolution>` entry for
    /// `(width, height, refresh_hz)` if no entry with this `(width, height)`
    /// already exists, and ensures `refresh_hz` is listed under
    /// `<global><g_refresh_rate>`, then writes the file back if anything
    /// changed. Returns whether the file was modified.
    ///
    /// Deliberately does plain string surgery rather than pulling in an XML
    /// crate — this file is only ever written by Nova (in this exact format)
    /// and the VDD Control GUI, so the `<resolutions>...</resolutions>` /
    /// `<global>...</global>` block structure is stable. Kept as a separate
    /// function from [`configure_mode`] so it can be unit tested against a
    /// fixture XML without touching the real driver config.
    fn patch_vdd_settings_xml(path: &Path, width: u32, height: u32, refresh_hz: u32) -> Result<bool, String> {
        let xml = std::fs::read_to_string(path).map_err(|e| format!("failed to read {}: {e}", path.display()))?;
        let mut out = xml;
        let mut changed = false;

        if !Self::xml_has_resolution(&out, width, height) {
            let entry = format!(
                "        <resolution>\n            <width>{width}</width>\n            <height>{height}</height>\n            <refresh_rate>{refresh_hz}</refresh_rate>\n        </resolution>\n"
            );
            out = Self::insert_before(&out, "</resolutions>", &entry)
                .ok_or_else(|| format!("{} has no </resolutions> closing tag", path.display()))?;
            changed = true;
        }

        if !Self::xml_has_global_refresh_rate(&out, refresh_hz) {
            let entry = format!("\t\t<g_refresh_rate>{refresh_hz}</g_refresh_rate>\n");
            out = Self::insert_before(&out, "</global>", &entry)
                .ok_or_else(|| format!("{} has no </global> closing tag", path.display()))?;
            changed = true;
        }

        if changed {
            std::fs::write(path, &out).map_err(|e| format!("failed to write {}: {e}", path.display()))?;
        }

        Ok(changed)
    }

    /// Ensures `<HDRPlus>true</HDRPlus>` is set in `vdd_settings.xml`.
    ///
    /// MttVDD ships with `HDRPlus=false` which means the virtual display does
    /// not advertise HDR10 capability in its EDID. Without this flag:
    ///   - Windows reports `advancedColorSupported=true` via the CCD API but
    ///     cannot actually apply the Advanced Color mode → infinite ACCESS_LOST
    ///     storm when `SET_ADVANCED_COLOR_STATE` is called.
    ///   - DXGI stays in BGRA8 (SDR) mode and the FP16→P010 VP blit produces
    ///     zero-byte frames.
    ///
    /// With `HDRPlus=true` the driver advertises proper HDR10 capability, the
    /// Advanced Color toggle works cleanly, and DXGI switches to
    /// `R16G16B16A16_FLOAT` (linear scRGB) as expected.
    ///
    /// Must be called before the devnode cycle in [`ensure_enabled_at_boot`]
    /// because MttVDD only re-reads the XML on (re)start.
    fn ensure_hdr_options(path: &Path) -> Result<bool, String> {
        let xml = std::fs::read_to_string(path)
            .map_err(|e| format!("failed to read {}: {e}", path.display()))?;

        // Simple tag-value replacement: swap false→true only when the tag exists.
        let mut out = xml;
        let mut changed = false;

        for (old, new) in [
            ("<HDRPlus>false</HDRPlus>",         "<HDRPlus>true</HDRPlus>"),
            ("<HDRPlus>False</HDRPlus>",         "<HDRPlus>true</HDRPlus>"),
        ] {
            if out.contains(old) {
                out = out.replace(old, new);
                changed = true;
            }
        }

        if changed {
            std::fs::write(path, &out)
                .map_err(|e| format!("failed to write {}: {e}", path.display()))?;
            println!("📝 vdd_settings.xml: HDRPlus enabled for Advanced Color / HDR10 support");
        }
        Ok(changed)
    }

    /// Does the `<resolutions>...</resolutions>` block contain a
    /// `<resolution>` entry with this exact `(width, height)`, regardless of
    /// its `<refresh_rate>` (the global refresh-rate list applies to every
    /// resolution, so one entry per `(width, height)` is enough).
    fn xml_has_resolution(xml: &str, width: u32, height: u32) -> bool {
        let Some(start) = xml.find("<resolutions>") else { return false };
        let Some(end) = xml[start..].find("</resolutions>") else { return false };
        let block = &xml[start..start + end];

        let width_tag = format!("<width>{width}</width>");
        let height_tag = format!("<height>{height}</height>");
        block.split("<resolution>").skip(1).any(|entry| entry.contains(&width_tag) && entry.contains(&height_tag))
    }

    /// Does the `<global>...</global>` block already list `refresh_hz` under
    /// `<g_refresh_rate>`?
    fn xml_has_global_refresh_rate(xml: &str, refresh_hz: u32) -> bool {
        let Some(start) = xml.find("<global>") else { return false };
        let Some(end) = xml[start..].find("</global>") else { return false };
        let block = &xml[start..start + end];
        block.contains(&format!("<g_refresh_rate>{refresh_hz}</g_refresh_rate>"))
    }

    /// Returns a copy of `haystack` with `insertion` spliced in at the start
    /// of the line containing the first occurrence of `marker` (so
    /// `insertion`'s own indentation/newlines line up cleanly with the
    /// existing closing tag rather than getting jammed mid-line), or `None`
    /// if `marker` isn't found.
    fn insert_before(haystack: &str, marker: &str, insertion: &str) -> Option<String> {
        let marker_idx = haystack.find(marker)?;
        let line_start = haystack[..marker_idx].rfind('\n').map(|i| i + 1).unwrap_or(0);
        let mut out = String::with_capacity(haystack.len() + insertion.len());
        out.push_str(&haystack[..line_start]);
        out.push_str(insertion);
        out.push_str(&haystack[line_start..]);
        Some(out)
    }

    // -------------------------------------------------------------
    // Enable / disable the monitor devnode
    // -------------------------------------------------------------

    /// Enables or disables the `Root\MttVDD` devnode in place (no
    /// reinstall/removal — same devnode, just `DICS_ENABLE`/`DICS_DISABLE`).
    ///
    /// [`open_devnode`] for the live `HDEVINFO` + `SP_DEVINFO_DATA`, then
    /// `SetupDiSetClassInstallParamsW` with an `SP_PROPCHANGE_PARAMS`
    /// (`DIF_PROPERTYCHANGE`, `DICS_ENABLE`/`DICS_DISABLE`,
    /// `DICS_FLAG_GLOBAL`) followed by `SetupDiCallClassInstaller`
    /// (`DIF_PROPERTYCHANGE`, ...) to commit it.
    ///
    /// `build.rs` embeds a `requireAdministrator` manifest in the
    /// `nova-server` binary, so Nova's process token is always elevated and
    /// this native call succeeds directly — no `devcon`/UAC fallback (that
    /// path used to stall `activate_for_stream` mid-session if the prompt
    /// wasn't answered immediately, see git history).
    pub fn set_enabled(&mut self, enabled: bool) -> Result<(), String> {
        let action = if enabled { "enable" } else { "disable" };

        match Self::set_enabled_native(enabled) {
            Ok(true) => {
                println!("✅ Root\\MttVDD devnode {}d", action);
                Ok(())
            }
            Ok(false) => Err("Root\\MttVDD devnode not found — is the driver installed?".to_string()),
            Err(e) => Err(format!("SetupDi{} property-change failed: {e}", if enabled { "Enable" } else { "Disable" })),
        }
    }

    /// Does the actual `DIF_PROPERTYCHANGE` dance for [`set_enabled`].
    /// Returns `Ok(true)` if applied, `Ok(false)` if `Root\MttVDD` isn't
    /// present, or `Err` (commonly `ERROR_ACCESS_DENIED` when unelevated).
    fn set_enabled_native(enabled: bool) -> windows::core::Result<bool> {
        let Some((hdevinfo, devinfo_data)) = Self::open_devnode()? else {
            return Ok(false);
        };

        unsafe {
            let mut params = SP_PROPCHANGE_PARAMS {
                ClassInstallHeader: SP_CLASSINSTALL_HEADER {
                    cbSize: std::mem::size_of::<SP_CLASSINSTALL_HEADER>() as u32,
                    InstallFunction: DIF_PROPERTYCHANGE,
                },
                StateChange: if enabled { DICS_ENABLE } else { DICS_DISABLE },
                Scope: DICS_FLAG_GLOBAL,
                HwProfile: 0,
            };

            let result = SetupDiSetClassInstallParamsW(
                hdevinfo,
                Some(&devinfo_data),
                Some(&mut params.ClassInstallHeader as *mut SP_CLASSINSTALL_HEADER as *const SP_CLASSINSTALL_HEADER),
                std::mem::size_of::<SP_PROPCHANGE_PARAMS>() as u32,
            )
            .and_then(|()| SetupDiCallClassInstaller(DIF_PROPERTYCHANGE, hdevinfo, Some(&devinfo_data)));

            let _ = SetupDiDestroyDeviceInfoList(hdevinfo);
            result.map(|()| true)
        }
    }

    /// Removes non-present ("phantom") MttVDD *monitor* devnodes.
    ///
    /// Every `DICS_ENABLE` of the `Root\MttVDD` adapter makes Windows PnP
    /// instantiate a fresh monitor child (`MONITOR\MTT1337`); the disable at
    /// stream end leaves that instance behind as a hidden non-present device.
    /// Left alone they stack up — one ghost "Generic Monitor" per session —
    /// polluting Device Manager and the display database. Apollo avoids this
    /// because its SudoVDA driver destroys the virtual monitor object itself
    /// on session end; with MttVDD the equivalent is removing the phantom
    /// devnode via SetupAPI (`DIF_REMOVE`, the `devcon removePhantoms` dance).
    ///
    /// Scope-limited on purpose: only devices whose hardware ID is exactly
    /// [`VDD_MONITOR_HWID`] AND whose devnode is not currently present are
    /// touched — physical monitors' phantom entries (which Windows keeps for
    /// per-monitor settings persistence) are never removed.
    ///
    /// Returns the number of devnodes removed.
    fn cleanup_phantom_monitors() -> Result<u32, String> {
        unsafe {
            // No DIGCF_PRESENT: enumerate ALL monitor-class devices, including
            // non-present ones — that's where the ghosts live.
            let hdevinfo = SetupDiGetClassDevsW(
                Some(&GUID_DEVCLASS_MONITOR),
                PCWSTR::null(),
                None,
                windows::Win32::Devices::DeviceAndDriverInstallation::SETUP_DI_GET_CLASS_DEVS_FLAGS(0),
            )
            .map_err(|e| format!("SetupDiGetClassDevs(monitor class): {e}"))?;

            let mut removed = 0u32;
            let mut index = 0u32;
            loop {
                let mut devinfo_data = SP_DEVINFO_DATA {
                    cbSize: std::mem::size_of::<SP_DEVINFO_DATA>() as u32,
                    ..Default::default()
                };
                if SetupDiEnumDeviceInfo(hdevinfo, index, &mut devinfo_data).is_err() {
                    break; // ERROR_NO_MORE_ITEMS
                }
                index += 1;

                // Hardware ID must be the VDD monitor (REG_MULTI_SZ).
                let mut buf = [0u8; 1024];
                let mut required = 0u32;
                if SetupDiGetDeviceRegistryPropertyW(
                    hdevinfo,
                    &devinfo_data,
                    SPDRP_HARDWAREID,
                    None,
                    Some(&mut buf),
                    Some(&mut required),
                )
                .is_err()
                {
                    continue;
                }
                if !Self::multi_sz_contains(&buf, VDD_MONITOR_HWID) {
                    continue;
                }

                // Present devnodes answer CM_Get_DevNode_Status with CR_SUCCESS;
                // phantoms fail (CR_NO_SUCH_DEVINST). Only phantoms are removed —
                // a live session's monitor is left untouched.
                let mut status = CM_DEVNODE_STATUS_FLAGS(0);
                let mut problem = CM_PROB(0);
                let cr = CM_Get_DevNode_Status(&mut status, &mut problem, devinfo_data.DevInst, 0);
                if cr == CR_SUCCESS {
                    continue;
                }

                match Self::dif_remove(hdevinfo, &devinfo_data) {
                    Ok(()) => removed += 1,
                    Err(e) => println!("⚠️  Could not remove phantom VDD monitor devnode: {e}"),
                }
            }

            let _ = SetupDiDestroyDeviceInfoList(hdevinfo);
            Ok(removed)
        }
    }

    /// Brings `Root\MttVDD` up once, at process startup, and leaves it
    /// enabled for the server's entire lifetime.
    ///
    /// [`ensure_installed`] + [`configure_mode`]`(width, height, refresh_hz)`,
    /// then [`set_enabled`]`(true)` only if [`is_enabled`] currently reports
    /// `false`. Unlike the old `activate_for_stream`, this never disables an
    /// already-enabled devnode: toggling MttVDD off and back on while a
    /// session is starting is what produced a transient 800x600 mode that
    /// raced the client's requested resolution (the "800x600 race
    /// condition"). Bringing the devnode up once, here, before any client can
    /// connect, means it has long since settled at the configured mode by the
    /// time [`activate_for_stream`] runs.
    ///
    /// Finally, [`isolate_virtual_display_at_boot`] snaps the virtual
    /// display's mode to 0x0 so it sits dormant — disconnected from the
    /// desktop, not an enumerable DXGI output, not visible in Display
    /// Settings — until a stream activates it.
    ///
    /// Returns the virtual display's GDI device name (e.g. `\\.\DISPLAY29`),
    /// if [`wait_for_virtual_display_device_name`] found one. `run()` passes
    /// this to `capture::DesktopCapturer::new_excluding` so the boot-time
    /// capturer's "first output" fallback can't bind to the virtual display.
    pub fn ensure_enabled_at_boot(&mut self, width: u32, height: u32, refresh_hz: u32) -> Result<Option<String>, String> {
        self.ensure_installed()?;

        // A Worker start HEALS the mode; it does not learn from it.
        //
        // Learning here was wrong and it cost the operator their resolution: a
        // Worker that exits before Windows finishes re-picking the physical
        // mode (see `reassert_physical_baseline`, and TerminateProcess after
        // the service's stop grace does it too) leaves the desktop at a
        // fallback mode, and the replacement Worker adopting that reading turned
        // one lost race into a permanent baseline — 1024x768 restored
        // faithfully, forever (live, 2026-08-17).
        //
        // A start is exactly the moment the reading cannot be trusted, and also
        // the moment a previous Worker's damage most needs undoing. So: if a
        // baseline is already recorded, put the desktop back to it; only a
        // machine that has never recorded one captures here.
        //
        // The trade, stated plainly: a resolution the operator changes by hand
        // while Nova is running is not adopted until the next stream starts
        // (`activate_for_stream`'s capture, which runs while the desktop is in
        // exactly the state they want preserved). If a Worker respawns before
        // that, their change is reverted once — visible in the log, undone by
        // starting a stream. Losing a deliberate change once beats inheriting a
        // fallback mode permanently.
        if Self::physical_baseline().is_empty() {
            self.capture_physical_baseline("worker startup (no baseline recorded yet)");
        } else {
            self.reassert_physical_baseline("worker startup");
        }

        self.configure_mode(width, height, refresh_hz)?;

        // Pre-seed every resolution/refresh-rate pair from SupportedDisplayModeList
        // into vdd_settings.xml BEFORE the single devnode cycle below. MttVDD
        // re-reads the XML only on (re)start — doing this once at boot means
        // activate_for_stream's force_resolution call always finds the requested
        // mode in the driver's table, regardless of which resolution the client
        // asks for, without needing another devcon cycle mid-session (which would
        // race the DXGI rebind). configure_mode is idempotent for already-present
        // entries, so this is cheap on repeat boots.
        let all_modes: &[(u32, u32, u32)] = &[
            (1280, 720, 30), (1280, 720, 60), (1280, 720, 120),
            (1920, 1080, 30), (1920, 1080, 60), (1920, 1080, 120),
            (2560, 1440, 60), (2560, 1440, 120),
            (3840, 2160, 30), (3840, 2160, 60), (3840, 2160, 120),
        ];
        for &(w, h, hz) in all_modes {
            if let Err(e) = self.configure_mode(w, h, hz) {
                println!("⚠️  VDD mode pre-seed {w}x{h}@{hz}Hz failed: {e}");
            }
        }
        println!("📋 VDD mode table pre-seeded with {} resolutions (720p/1080p/1440p/4K × 30/60/120Hz)",
            all_modes.len());

        // Enable HDRPlus in vdd_settings.xml so the driver advertises HDR10
        // capability in its EDID. Required for DisplayConfigSetDeviceInfo
        // (SET_ADVANCED_COLOR_STATE) to actually work — without it the VDD reports
        // no HDR in its EDID and Windows triggers an infinite ACCESS_LOST storm.
        match Self::ensure_hdr_options(&self.vdd_settings_path()) {
            Ok(true)  => println!("📝 HDRPlus enabled in vdd_settings.xml — driver will advertise HDR10 after devnode cycle"),
            Ok(false) => println!("✅ HDRPlus already enabled in vdd_settings.xml"),
            Err(e)    => println!("⚠️  Could not patch HDRPlus in vdd_settings.xml: {e}"),
        }

        // ── Never enable the VDD on the sign-in screen ──────────────────────
        //
        // Enabling the devnode makes Windows re-apply the CCD database entry
        // for the {physical + VDD} display set — and that entry is the
        // HEADLESS one whenever a stream's teardown could not overwrite it
        // (a shutdown mid-stream reaches teardown on Windows' secure
        // shutdown desktop, where the restore fails with error 5). On the
        // sign-in screen the repair cannot run either: SetDisplayConfig is
        // refused there for every identity. The result was the logon screen
        // drawn on an invisible 4K virtual monitor, the physical monitor
        // black, and nobody able to sign in locally to fix it (live
        // 2026-11-09; the same error-5 boot appears in the log since
        // 2026-10-16, invisible whenever someone signed in quickly enough
        // for a post-login Worker to heal it).
        //
        // The cycle's only other job is refreshing MttVDD's mode table from
        // vdd_settings.xml, and every stream's activation enables the devnode
        // from cold anyway, which reads the XML. So on the secure desktop the
        // cycle is simply not done.
        if Self::input_desktop_is_secure() {
            println!("🕶️  Sign-in screen is up — skipping the boot VDD cycle (enabling it here lets \
                Windows restore a saved headless layout that cannot be undone until someone signs in)");
            if self.is_enabled() {
                // Left enabled: power was cut or the host died mid-stream. A
                // device disable is PnP, not SetDisplayConfig, so it IS
                // allowed here — and removing the only active display makes
                // Windows fall back to the physical one.
                println!("🩹 VDD devnode is enabled with nobody signed in — parking it so Windows \
                    falls back to the physical display");
                let parked = self.park_devnode("sign-in screen at boot");
                // Mode and database repair need the interactive desktop.
                self.boot_heal_pending = true;
                if !parked {
                    println!("⚠️  Could not park the VDD on the sign-in screen — it will be healed \
                        as soon as someone signs in (or a stream starts and ends)");
                }
            }
            return Ok(None);
        }

        // The devnode enable/isolate/disable dance below is a REAL, visible
        // topology change (the physical monitor gets briefly displaced and
        // restored) — fine once per boot, but the service's SYSTEM-fallback
        // upgrade path (service.rs) can now spawn a second host within well
        // under a second of the first (fallback host → interactive upgrade
        // once a real user token appears), and a naive second cycle here is
        // exactly what got reported live (2026-07-20) as "the monitor is
        // being hijacked on install" — every SECOND host in the same boot
        // was redoing this cycle for no reason (the mode-table writes above
        // are already idempotent/no-ops by then). `--skip-vdd-cycle` (set by
        // the service on every spawn after the first this run) skips it here
        // — the config-file work above still runs (cheap, harmless), just not
        // the devnode toggle.
        if crate::service::should_skip_vdd_cycle() {
            println!("🕶️  VDD devnode cycle already done by a sibling host this boot — skipping");
            // ...but DO heal an orphaned virtual display before returning.
            //
            // A Worker that dies without completing `deactivate_after_stream`
            // (sign-out kills it, a crash, a hard TerminateProcess after the
            // grace period) leaves the VDD enabled and still PRIMARY, with the
            // physical outputs parked — the "true headless" topology. The
            // replacement Worker used to return straight from here, so it
            // inherited that topology and captured a virtual display that
            // nothing renders to any more: a black screen with only the mouse
            // cursor on it, exactly as reported live (2026-08-11) after signing
            // out. Restoring the physical topology and parking the devnode is
            // the same work `deactivate_after_stream` would have done.
            //
            // Costs nothing in the normal case: a Worker that shut down
            // cleanly already left the devnode disabled, so `is_enabled()` is
            // false and this is a single cheap query with no visible change.
            if self.is_enabled() {
                println!("🩹 VDD devnode was left enabled by a previous host — restoring the \
                    physical display topology before capture starts");
                self.heal_orphaned_devnode("orphaned-VDD heal");
            }
            return Ok(None);
        }

        // Cycle the devnode once so MttVDD re-reads the freshly-written
        // vdd_settings.xml (IddCx only picks up the XML on (re)start).
        if self.is_enabled() {
            println!("✅ Root\\MttVDD already enabled — cycling to refresh mode table");
            self.set_enabled(false)?;
        }
        self.set_enabled(true)?;

        // While the devnode is briefly live, grab its GDI device name and
        // deactivate its CCD path. This updates the topology database so
        // Windows won't auto-promote the VDD to primary if a prior session
        // crashed and left it as the active primary in the CCD database.
        let virtual_device = Self::wait_for_virtual_display_device_name();
        Self::isolate_virtual_display_at_boot(virtual_device.as_deref());

        // Hardware-level disable: the devnode is now fully dormant.
        //
        // Why this beats CCD-parking alone:
        //   A CCD-parked (but still enabled) devnode remains visible to the
        //   PnP enumerator, DXGI, and the firmware display registry. On a
        //   graphics-stack crash the OS re-reads those structures at the next
        //   boot and can still hand the VDD the $GDI_PRIMARY flag before any
        //   Nova code has a chance to run.
        //   A SetupAPI-disabled devnode (CM_PROB_DISABLED) is invisible to all
        //   of those paths — Windows cannot promote it to primary regardless of
        //   what the CCD database says.
        //
        // Intentionally runs AFTER isolate_virtual_display_at_boot so the CCD
        // database is consistent ("VDD inactive") before the devnode disappears.
        if self.park_devnode("boot cycle") {
            println!("🕶️  Root\\MttVDD devnode hardware-disabled at boot — will enable on client connect only");
        } else {
            println!("⚠️  Root\\MttVDD devnode is STILL ENABLED after the boot cycle — the next \
                Worker start or stream teardown will retry");
        }

        // Sweep phantom VDD monitor devnodes left by the boot cycle above and
        // by any sessions that never reached deactivate_after_stream (crash,
        // taskkill /F) — keeps the device tree at zero ghosts every boot.
        match Self::cleanup_phantom_monitors() {
            Ok(0) => {}
            Ok(n) => println!("🧹 Boot sweep: removed {n} phantom virtual-monitor devnode(s)"),
            Err(e) => println!("⚠️  Boot phantom-monitor sweep: {e}"),
        }

        // The devnode cycle above briefly took the VDD onto the desktop and
        // `isolate_virtual_display_at_boot` re-lit the physical output to get
        // rid of it again — another SDC_TOPOLOGY_EXTEND, another mode Windows
        // chose. Assert the baseline captured at the top of this function, so
        // a Worker start can never be what leaves the monitor at a fallback
        // mode.
        self.reassert_physical_baseline("boot devnode cycle");

        // Return None: VDD is disabled and absent from GDI enumeration.
        // lib.rs passes this to WgcCapturer::new_excluding(None) so the WGC
        // capturer binds the physical primary with no VDD exclusion needed.
        Ok(None)
    }

    /// True while the sign-in / lock / UAC (Winlogon) desktop has input —
    /// where SetDisplayConfig is refused with error 5 for every identity.
    /// Asked of Windows directly: at boot the desktop-switch monitor may not
    /// have made its first observation yet.
    fn input_desktop_is_secure() -> bool {
        use crate::capture::desktop_switch::{probe_input_desktop, InputDesktop};
        matches!(probe_input_desktop(), InputDesktop::Secure | InputDesktop::ScreenSaver)
    }

    /// Disable the devnode, retrying while the driver finishes starting.
    ///
    /// A disable issued straight after an enable failed with
    /// `ERROR_INVALID_DATA` on every error-5 boot (2026-10-16 → 2026-11-09)
    /// — the device was still starting — while the same disable on a device
    /// that had been running for hours succeeded even on the shutdown
    /// desktop. So: a few attempts, half a second apart. Returns whether the
    /// devnode ended up disabled.
    fn park_devnode(&mut self, why: &str) -> bool {
        const ATTEMPTS: u32 = 6;
        for attempt in 1..=ATTEMPTS {
            match self.set_enabled(false) {
                Ok(()) => return true,
                Err(e) if attempt < ATTEMPTS => {
                    println!("⏳ VDD park ({why}) attempt {attempt}/{ATTEMPTS} failed: {e} — retrying");
                    std::thread::sleep(std::time::Duration::from_millis(500));
                }
                Err(e) => println!("⚠️  VDD park ({why}) gave up after {ATTEMPTS} attempts: {e}"),
            }
        }
        !self.is_enabled()
    }

    /// Put the desktop back the way a clean teardown would have left it, for a
    /// devnode some earlier host left enabled with no stream on it: physical
    /// path re-lit and saved to the CCD database as "VDD inactive", devnode
    /// parked, phantom monitors swept, physical mode re-asserted. Needs the
    /// interactive desktop (the CCD half is error 5 anywhere else).
    fn heal_orphaned_devnode(&mut self, why: &str) {
        let orphan = Self::wait_for_virtual_display_device_name();
        Self::isolate_virtual_display_at_boot(orphan.as_deref());
        self.park_devnode(why);
        match Self::cleanup_phantom_monitors() {
            Ok(0) => {}
            Ok(n) => println!("🧹 Removed {n} phantom virtual-monitor devnode(s)"),
            Err(e) => println!("⚠️  Phantom-monitor sweep: {e}"),
        }
        // The heal re-lights the physical output with SDC_TOPOLOGY_EXTEND,
        // which picks its own mode — the same "Windows guesses" path as the
        // teardown — so the persisted baseline gets the last word.
        self.reassert_physical_baseline(why);
    }

    /// The Master's backstop at OS shutdown (service PRESHUTDOWN): park a VDD
    /// devnode that no Worker teardown got to.
    ///
    /// A clean teardown always leaves the devnode disabled, so normally this
    /// is one status query and nothing else. It acts only when the Worker
    /// crashed, was killed mid-stream, or lost its own `WM_ENDSESSION` race,
    /// which leaves the VDD enabled and primary. Parked here, the next boot
    /// starts with only the physical display present, so Windows lights it
    /// from its own database entry and the sign-in screen is visible, instead
    /// of relying on the boot-time park in [`Self::ensure_enabled_at_boot`].
    ///
    /// Only the PnP disable, never `SetDisplayConfig`: by PRESHUTDOWN the
    /// user session has been logged off and the input desktop is the secure
    /// one, where every CCD call fails with error 5 (2026-11-09) but a device
    /// disable still works. Static and instance-free on purpose: a
    /// `VirtualDisplay` value would run its teardown in `Drop`.
    pub fn park_at_system_shutdown() {
        if !Self::devnode_enabled() {
            return;
        }
        println!("🩹 Shutdown: the VDD devnode is still enabled (no Worker teardown reached it) \
            — parking it so the next boot starts on the physical display");
        const ATTEMPTS: u32 = 3;
        for attempt in 1..=ATTEMPTS {
            match Self::set_enabled_native(false) {
                Ok(true) => {
                    println!("✅ Shutdown: VDD devnode parked");
                    return;
                }
                Ok(false) => return, // driver not present after all
                Err(e) if attempt < ATTEMPTS => {
                    println!("⏳ Shutdown VDD park attempt {attempt}/{ATTEMPTS} failed: {e} — retrying");
                    std::thread::sleep(std::time::Duration::from_millis(300));
                }
                Err(e) => println!("⚠️  Shutdown VDD park gave up: {e} (the next boot parks it on \
                    the sign-in screen instead)"),
            }
        }
    }

    /// See [`Self::boot_heal_pending`]. Cheap enough to poll every loop pass.
    pub fn boot_heal_pending(&self) -> bool {
        self.boot_heal_pending
    }

    /// Finish what the sign-in-screen boot could not: call once the
    /// interactive desktop is back and no stream owns the display.
    pub fn finish_deferred_boot_heal(&mut self) {
        if !self.boot_heal_pending || self.active {
            return;
        }
        self.boot_heal_pending = false;
        println!("🖥️  Signed in — finishing the display repair the sign-in screen blocked");
        if self.is_enabled() {
            self.heal_orphaned_devnode("deferred boot heal");
        } else {
            // Parked successfully at boot; Windows chose the physical mode
            // on its own, so only the mode needs putting back.
            self.reassert_physical_baseline("deferred boot heal");
        }
    }

    // -------------------------------------------------------------
    // Device naming
    // -------------------------------------------------------------

    /// Set the `Root\MttVDD` adapter devnode's friendly name to `display_name`.
    ///
    /// Windows uses `SPDRP_FRIENDLYNAME` as the device label shown in Device
    /// Manager and, on most Windows 11 builds, in the "Display" page of Settings
    /// when the virtual monitor is active.  The change is written to the registry
    /// immediately and persists until Nova renames it again (e.g. on the next
    /// session with a different client) or the driver is reinstalled.
    ///
    /// Called from `lib.rs` right after `activate_for_stream` succeeds, so the
    /// virtual display is already the active output when the rename lands.
    /// Requires administrator privileges (embedded manifest guarantees this).
    pub fn rename_devnode(&self, display_name: &str) -> Result<(), String> {
        let Some((hdevinfo, mut devinfo_data)) = Self::open_devnode()
            .map_err(|e| format!("enumerate display devnodes: {e}"))? else {
            return Err("Root\\MttVDD devnode not found — driver not installed?".to_string());
        };

        // REG_SZ: UTF-16LE, null-terminated.
        let name_w: Vec<u16> = display_name.encode_utf16().chain(std::iter::once(0)).collect();
        let bytes: Vec<u8>   = name_w.iter().flat_map(|c| c.to_le_bytes()).collect();

        let result = unsafe {
            SetupDiSetDeviceRegistryPropertyW(
                hdevinfo,
                &mut devinfo_data,
                SPDRP_FRIENDLYNAME,
                Some(&bytes),
            )
        };
        unsafe { let _ = SetupDiDestroyDeviceInfoList(hdevinfo); }
        result.map_err(|e| format!("rename VDD devnode to \"{display_name}\": {e}"))
    }

    /// Phase 5.3: immediately after enabling `Root\MttVDD`, detaches the
    /// virtual display by snapping its mode to 0x0 via the legacy
    /// `ChangeDisplaySettingsExW`/`DEVMODEW` API — not CCD.
    ///
    /// Phase 5.2 did this via `SetDisplayConfig` (clearing
    /// `DISPLAYCONFIG_PATH_ACTIVE` on just the virtual display's CCD path),
    /// but that left the IDD part of an extended desktop at 800x600: it could
    /// still become DXGI output 0, so `DesktopCapturer::new()`'s startup
    /// default bound to the dummy monitor instead of the physical primary for
    /// App 1/Desktop. Setting the resolution to 0x0 is the documented way to
    /// fully disconnect a display from the desktop while keeping its
    /// driver/devnode enabled and enumerable — [`activate_for_stream`]'s
    /// later [`force_resolution`] call (a real width/height with
    /// `CDS_RESET`) is what brings it back for a stream.
    ///
    /// Takes the virtual display's GDI device name (`\\.\DISPLAYn`), already
    /// resolved by [`ensure_enabled_at_boot`] via
    /// [`wait_for_virtual_display_device_name`] — `None` if it never appeared
    /// in GDI enumeration.
    ///
    /// Uses [`ccd_deactivate_vdd_path`] to clear `DISPLAYCONFIG_PATH_ACTIVE`
    /// on the VDD's CCD path via `SetDisplayConfig(SDC_USE_SUPPLIED_DISPLAY_CONFIG
    /// | SDC_SAVE_TO_DATABASE)`.  The legacy `ChangeDisplaySettingsExW(0×0)`
    /// approach is intentionally NOT used: MttVDD's IddCx driver rejects 0×0
    /// with `DISP_CHANGE_BADMODE (-2)` because 0×0 is not in its mode list,
    /// so the old two-call stage+apply sequence always bailed out early and the
    /// VDD remained in the active topology — visible in Display Settings as a
    /// second monitor and sometimes promoted to primary.
    ///
    /// Best-effort: logs success or failure and never blocks
    /// [`ensure_enabled_at_boot`]'s return.
    fn isolate_virtual_display_at_boot(virtual_device: Option<&str>) {
        let Some(virtual_device) = virtual_device else {
            println!("⚠️  Root\\MttVDD enabled but never appeared in GDI enumeration — cannot isolate it at boot");
            return;
        };
        // Preferred path: deactivate VDD AND restore physical primary position
        // in a single SetDisplayConfig call. On a fresh install (the installer just
        // activated the driver) Windows may assign the VDD to (0,0) and displace
        // the physical monitor to (1920,0). ccd_deactivate_vdd_path only clears
        // the ACTIVE flag — without also zeroing the physical source position the
        // physical monitor stays at the non-zero offset and GDI treats it as
        // non-primary, causing the "primary becomes secondary on install" bug.
        match Self::ccd_isolate_vdd_and_restore_primary(virtual_device) {
            Ok(()) => println!("🖥️  {virtual_device} dormant — physical display(s) restored to primary position"),
            Err(e) => {
                println!("⚠️  Atomic VDD isolate+restore failed ({e}) — falling back to deactivate-only");
                match Self::ccd_deactivate_vdd_path(virtual_device) {
                    Ok(true)  => println!("✅ {virtual_device} already dormant at boot"),
                    Ok(false) => println!("🕶️  {virtual_device} removed from active CCD topology"),
                    Err(e2)   => println!("⚠️  ccd_deactivate_vdd_path also failed: {e2}"),
                }
            }
        }
    }

    /// True when `path`'s source resolves (via GDI name) to `device`.
    fn path_is_device(path: &DISPLAYCONFIG_PATH_INFO, device: &str) -> bool {
        Self::gdi_device_name_for_source(path.sourceInfo.adapterId, path.sourceInfo.id)
            .is_some_and(|n| n.eq_ignore_ascii_case(device))
    }

    /// Re-lights the physical display path(s) via `SDC_TOPOLOGY_EXTEND` and
    /// waits until at least one active non-VDD path appears in the committed
    /// topology. Returns the VDD's **current** GDI name — DWM may assign the
    /// VDD a new display number during the extend (same rename behaviour as
    /// in [`activate_for_stream`]'s settle loop), so callers must match
    /// against the returned name, not the one they passed in.
    ///
    /// Needed when the CCD database restored the persisted "true headless"
    /// topology (VDD primary, physical paths inactive) on devnode arrival —
    /// the state a crash or unclean shutdown mid-stream leaves behind. A
    /// repair cannot simply deactivate the VDD path from there: a supplied
    /// config with zero active displays is rejected with
    /// `ERROR_INVALID_PARAMETER`/87 (the historic "isolate+restore error 87").
    fn extend_topology_and_wait_for_physical(virtual_device: &str) -> Result<String, String> {
        println!("🔌 Physical display paths inactive (headless topology restored from CCD database) — re-lighting via SDC_TOPOLOGY_EXTEND");
        let status = unsafe {
            SetDisplayConfig(
                None::<&[DISPLAYCONFIG_PATH_INFO]>,
                None::<&[DISPLAYCONFIG_MODE_INFO]>,
                SDC_APPLY | SDC_TOPOLOGY_EXTEND,
            )
        };
        if status != 0 {
            return Err(format!("SetDisplayConfig(SDC_TOPOLOGY_EXTEND) error {status}"));
        }

        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        loop {
            // The extend may renumber the VDD's GDI device — re-resolve it by
            // its MttVDD identity rather than trusting the caller's name.
            let vdd_now = Self::find_vdd_attached_to_desktop()
                .unwrap_or_else(|| virtual_device.to_string());
            if let Ok((paths, _)) = Self::query_active_topology() {
                if paths.iter().any(|p| !Self::path_is_device(p, &vdd_now)) {
                    println!("✅ Physical display path active again (VDD currently {vdd_now})");
                    return Ok(vdd_now);
                }
            }
            if std::time::Instant::now() >= deadline {
                return Err("physical display path did not activate within 5 s of SDC_TOPOLOGY_EXTEND".to_string());
            }
            std::thread::sleep(std::time::Duration::from_millis(100));
        }
    }

    /// Deactivates the VDD's CCD path AND zeros the source-mode position of
    /// every remaining active physical path back to `(0,0)` in a single
    /// `SetDisplayConfig` call.
    ///
    /// [`ccd_deactivate_vdd_path`] only clears `DISPLAYCONFIG_PATH_ACTIVE` on
    /// the VDD entry. When Windows auto-promotes the VDD to `(0,0)` on devnode
    /// enable it simultaneously displaces the physical monitor to a non-zero
    /// position. Clearing the VDD flag without restoring the physical position
    /// leaves the host monitor stranded — GDI no longer recognises it as primary
    /// because no active source sits at the desktop origin.
    ///
    /// Queries `QDC_ONLY_ACTIVE_PATHS`, not `QDC_ALL_PATHS`: the all-paths
    /// array carries one entry per (source × target) permutation plus stale
    /// entries right after a devnode cycle, both of which trip
    /// `SetDisplayConfig`'s validation (`ERROR_INVALID_PARAMETER`/87 — see
    /// [`restore_topology`]'s doc for the permutation trap). The active-paths
    /// array is exactly the committed topology and round-trips reliably
    /// (same pattern as [`force_resolution`]).
    ///
    /// When the VDD is the ONLY active display (the database restored the
    /// saved headless topology on devnode arrival), the physical paths are
    /// first re-lit via [`extend_topology_and_wait_for_physical`] — without
    /// that, deactivating the VDD would supply a zero-active-path config,
    /// which is exactly the long-standing boot/disconnect "error 87".
    ///
    /// Using `SDC_ALLOW_CHANGES` lets Windows resolve any source-mode overlap
    /// produced by zeroing (relevant when multiple physical monitors are active)
    /// while still honouring the intent of restoring the primary to `(0,0)`.
    /// `SDC_SAVE_TO_DATABASE` deliberately persists the healed "physical
    /// primary, VDD inactive" state, overwriting the poisoned headless entry
    /// so the next devnode arrival doesn't blank the desktop again.
    fn ccd_isolate_vdd_and_restore_primary(virtual_device: &str) -> Result<(), String> {
        let mut vdd_name = virtual_device.to_string();
        let (mut paths, mut modes) = Self::query_active_topology()?;

        if !paths.iter().any(|p| Self::path_is_device(p, &vdd_name)) {
            return Ok(()); // VDD not in the active topology — already dormant
        }

        if !paths.iter().any(|p| !Self::path_is_device(p, &vdd_name)) {
            vdd_name = Self::extend_topology_and_wait_for_physical(&vdd_name)?;
            let fresh = Self::query_active_topology()?;
            paths = fresh.0;
            modes = fresh.1;
        }

        let mut found_physical = false;
        for path in &mut paths {
            if Self::path_is_device(path, &vdd_name) {
                path.flags &= !DISPLAYCONFIG_PATH_ACTIVE;
                continue;
            }
            found_physical = true;
            // Return physical source to the desktop origin so GDI recognises
            // it as the primary display. For single-monitor setups this is
            // always correct; for multi-monitor, SDC_ALLOW_CHANGES separates
            // any resulting overlap automatically.
            let idx = unsafe { path.sourceInfo.Anonymous.modeInfoIdx } as usize;
            if idx < modes.len() && modes[idx].infoType == DISPLAYCONFIG_MODE_INFO_TYPE_SOURCE {
                modes[idx].Anonymous.sourceMode.position = POINTL { x: 0, y: 0 };
            }
        }
        if !found_physical {
            return Err("no active physical display path — refusing to apply an empty topology".to_string());
        }

        let flags = SDC_APPLY | SDC_USE_SUPPLIED_DISPLAY_CONFIG | SDC_SAVE_TO_DATABASE | SDC_ALLOW_CHANGES;
        let status = unsafe { SetDisplayConfig(Some(&paths), Some(&modes), flags) };
        if status != 0 {
            return Err(format!("SetDisplayConfig(isolate_vdd + restore_primary) error {status}"));
        }
        Ok(())
    }

    /// Clears `DISPLAYCONFIG_PATH_ACTIVE` on every active CCD path whose
    /// source resolves to `virtual_device`, leaving all physical paths
    /// untouched.  `SDC_SAVE_TO_DATABASE` persists the "VDD dormant" state so
    /// Windows does not auto-promote the virtual monitor to primary on the
    /// next reboot.
    ///
    /// Queries `QDC_ONLY_ACTIVE_PATHS` (see
    /// [`ccd_isolate_vdd_and_restore_primary`] for why `QDC_ALL_PATHS` arrays
    /// are 87-prone), and — when the VDD turns out to be the ONLY active
    /// display (database restored the saved headless topology on devnode
    /// arrival) — re-lights the physical paths via
    /// [`extend_topology_and_wait_for_physical`] first, then retries on the
    /// fresh topology. Deactivating the sole active display would otherwise
    /// supply a zero-active-path config → `ERROR_INVALID_PARAMETER`/87.
    ///
    /// Returns `Ok(true)` when the VDD was already inactive (no-op),
    /// `Ok(false)` when it was found and successfully deactivated.
    fn ccd_deactivate_vdd_path(virtual_device: &str) -> Result<bool, String> {
        let mut vdd_name = virtual_device.to_string();

        for attempt in 0..2 {
            let (mut paths, modes) = Self::query_active_topology()?;

            let mut found = false;
            let mut physical_active = false;
            for path in &mut paths {
                if Self::path_is_device(path, &vdd_name) {
                    path.flags &= !DISPLAYCONFIG_PATH_ACTIVE;
                    found = true;
                } else {
                    physical_active = true;
                }
            }

            if !found {
                return Ok(true); // VDD not in active topology — already dormant
            }

            if !physical_active {
                if attempt == 1 {
                    return Err("physical display path still inactive after SDC_TOPOLOGY_EXTEND".to_string());
                }
                vdd_name = Self::extend_topology_and_wait_for_physical(&vdd_name)?;
                continue; // retry against the freshly-extended topology
            }

            let flags = SDC_APPLY | SDC_USE_SUPPLIED_DISPLAY_CONFIG | SDC_SAVE_TO_DATABASE | SDC_ALLOW_CHANGES;
            let status = unsafe { SetDisplayConfig(Some(&paths), Some(&modes), flags) };
            if status != 0 {
                return Err(format!("SetDisplayConfig could not deactivate VDD CCD path (error {status})"));
            }
            return Ok(false);
        }
        unreachable!("loop always returns within two attempts")
    }

    // -------------------------------------------------------------
    // Stream start/stop orchestration (Task 2)
    // -------------------------------------------------------------

    /// Full "App 5 launched" sequence. See module-level "DXGI Handoff
    /// Strategy" docs for what happens after this returns (capture/encoder
    /// re-hook, which lives outside this module).
    ///
    /// Steps:
    ///   0. (moved out — Phase 15.1) The pre-stream default audio endpoint is
    ///      captured by `crate::audio::arm_endpoint_restore()`, which the
    ///      CALLER (lib.rs) invokes before this function, so the armed id is
    ///      the *real* host speaker regardless of what the topology swap
    ///      below does to the default-device guess. This module no longer
    ///      touches audio state.
    ///   1. [`query_database_topology`] → local `saved_topology` — a snapshot
    ///      of the CCD database's full current paths/modes (including
    ///      inactive ones, e.g. the dormant virtual-display path left by
    ///      [`isolate_virtual_display_at_boot`]), before anything is mutated.
    ///      `Root\MttVDD` is already enabled ([`ensure_enabled_at_boot`] ran
    ///      at startup), so this is the "how do I put everything back"
    ///      baseline. `QDC_DATABASE_CURRENT`, not `QDC_ONLY_ACTIVE_PATHS`/
    ///      `QDC_ALL_PATHS` — see [`Self::saved_topology`] for why.
    ///   2. [`configure_mode`]`(width, height, refresh_hz)` — usually a
    ///      no-op at this point: [`ensure_enabled_at_boot`] already cycled
    ///      `Root\MttVDD` once at startup (before
    ///      [`crate::capture::DesktopCapturer::new`] bound to anything)
    ///      specifically so the driver's mode table is current. No devnode
    ///      cycle here — doing it per-stream raced the DXGI rebind that
    ///      follows this call against the IDD's transient post-cycle mode
    ///      (see `run()`'s "Enable Root\\MttVDD ONCE" comment). If
    ///      `width`x`height`@`refresh_hz` truly isn't in the driver's table
    ///      yet (first time this resolution has ever been requested),
    ///      [`force_resolution`] below fails with `DISP_CHANGE_BADMODE` (-2)
    ///      — but `configure_mode` has by then persisted it to
    ///      `vdd_settings.xml`, so the next boot's cycle picks it up.
    ///   3. [`set_primary_display`]`(virtual_device)` — repositions the
    ///      virtual monitor's CCD source to the (0,0) desktop origin (the new
    ///      primary), shifting whatever was there beside it. Uses
    ///      `QueryDisplayConfig`/`SetDisplayConfig` (CCD), not the legacy
    ///      `ChangeDisplaySettingsExW`/`CDS_SET_PRIMARY` path — the latter is
    ///      rejected outright (`DISP_CHANGE_FAILED`) on this driver stack even
    ///      as a no-op (see diagnostics in the test module).
    ///   4. [`deactivate_other_paths`]`(virtual_device)` — clears
    ///      `DISPLAYCONFIG_PATH_ACTIVE` on every other active path, so the
    ///      virtual display becomes the ONLY active output ("true headless").
    ///   5. [`force_resolution`]`(&virtual_device, width, height, refresh_hz)`
    ///      — explicitly snaps the virtual monitor's active mode to the
    ///      Moonlight-requested resolution/refresh via
    ///      `ChangeDisplaySettingsExW`. Steps 3-4 (CCD) only route/activate
    ///      paths; they never change which advertised mode is current, so
    ///      without this the virtual display stays at whatever mode it booted
    ///      into (typically the 800x600 failsafe).
    ///   6. [`wait_for_display_resolution`], then `self.saved_topology` /
    ///      `self.active_device_name` / `self.active = true`.
    pub fn activate_for_stream(&mut self, width: u32, height: u32, refresh_hz: u32) -> Result<(), String> {
        // Before ANY topology mutation: record what mode the physical
        // monitor(s) are in, so teardown can put them back explicitly instead
        // of hoping Windows remembers. The topology snapshot below restores
        // *which paths were lit*; this restores *what they were lit at*. They
        // are separate failures and this one was live-measured — see the
        // PhysicalMode section header.
        self.capture_physical_baseline("pre-stream");

        let saved_topology = Self::query_database_topology()?;
        println!("📸 Saved current display topology from the CCD database ({} path(s))", saved_topology.0.len());

        // Guard against clobbering a good "restore to" baseline with a
        // degenerate one. If Nova is already headless from a PRIOR activation
        // that was never torn down (e.g. the client relaunches app 5 — /launch
        // always resets `client.activated`, so lib.rs re-runs pre-activation
        // even though the VDD is still primary from before), the CCD
        // database's "current" topology at this point is whatever the FIRST
        // activation's `SDC_SAVE_TO_DATABASE` persisted: the virtual display
        // alone, primary, every physical path already inactive. Blindly
        // re-arming `EMERGENCY_SNAPSHOT`/`self.saved_topology` from that
        // capture leaves a later crash/sign-out/shutdown with nothing to
        // restore TO but the headless state itself — confirmed live
        // (2026-07-20 sign-out): `restore_topology` deactivated the sole
        // remaining path, submitted a zero-active-path config, and
        // `SetDisplayConfig` rejected it with error 87, leaving the physical
        // monitor dark. Detect this by checking whether the fresh capture has
        // any active path besides the VDD we already know about; if not, and
        // something is already armed, keep it instead of overwriting it.
        let already_headless = self.active_device_name.as_deref().is_some_and(|prev_vdd| {
            !saved_topology.0.iter().any(|p| {
                p.flags & DISPLAYCONFIG_PATH_ACTIVE != 0 && !Self::path_is_device(p, prev_vdd)
            })
        });
        let keep_existing_snapshot = already_headless && EMERGENCY_SNAPSHOT.lock().unwrap().is_some();
        if keep_existing_snapshot {
            println!("📸 CCD database already reflects the headless topology (no physical path captured) \
                — keeping the previously-armed restore snapshot instead of overwriting it");
        }

        // configure_mode must run BEFORE enabling the devnode so MttVDD reads
        // the correct vdd_settings.xml on startup (IddCx reads it at start time).
        self.configure_mode(width, height, refresh_hz)?;

        // On-demand hardware enable — the devnode was left disabled at boot by
        // ensure_enabled_at_boot. Enabling here gives DXGI/CCD a live IddCx
        // adapter exactly when the stream needs it and for no longer.
        if !self.is_enabled() {
            if let Err(e) = self.set_enabled(true) {
                println!("❌ VDD ENABLE FAILED — cannot start the virtual display: {e}");
                self.log_vdd_diagnostics();
                return Err(e);
            }
        }

        let Some(mut virtual_device) = Self::wait_for_virtual_display_device_name() else {
            println!("❌ VDD enabled but never appeared in GDI enumeration — driver loaded without creating a display");
            self.log_vdd_diagnostics();
            return Err("timed out waiting for the virtual display to appear in GDI enumeration".to_string());
        };

        // ── Topology guard: prevent primary-display hijack on enable ──────────
        // When the devnode comes online Windows consults the CCD database to
        // determine where the new output belongs. If a prior crashed session
        // left the VDD as the stored primary, Windows may hand it the
        // DISPLAYCONFIG_PATH_ACTIVE flag with position (0,0) before any Nova
        // code runs — causing a black screen on the physical monitor.
        //
        // Calling ccd_deactivate_vdd_path immediately after the devnode
        // appears in GDI ensures the VDD path is explicitly NOT active in the
        // CCD topology. The physical GPU paths keep their DISPLAYCONFIG_PATH_ACTIVE
        // flags and remain at (0,0). The subsequent SDC_TOPOLOGY_EXTEND then
        // re-adds the VDD as a *secondary* (not primary) display.
        match Self::ccd_deactivate_vdd_path(&virtual_device) {
            Ok(true)  => {} // already inactive — no primary steal occurred
            Ok(false) => println!("🛡️  Topology guard: cleared VDD from active CCD path on enable — physical primary retained"),
            Err(e)    => println!("⚠️  Topology guard ccd_deactivate_vdd_path: {e} — proceeding"),
        }

        // The devnode is now hardware-enabled but CCD-inactive. Use
        // SDC_TOPOLOGY_EXTEND to add the VDD to the desktop as a secondary
        // display (not primary) so force_resolution can target it.
        println!("🔌 Extending desktop topology to include VDD via SDC_TOPOLOGY_EXTEND...");
        let ext_status = unsafe {
            SetDisplayConfig(
                None::<&[DISPLAYCONFIG_PATH_INFO]>,
                None::<&[DISPLAYCONFIG_MODE_INFO]>,
                SDC_APPLY | SDC_TOPOLOGY_EXTEND,
            )
        };
        if ext_status == 0 {
            // SDC_TOPOLOGY_EXTEND adds the VDD to the desktop asynchronously.
            // DWM may assign it a NEW GDI display number (e.g. DISPLAY17 instead
            // of DISPLAY15 from the boot-time enable). Polling EnumDisplaySettingsW
            // on the old name therefore always returns 0×0.
            //
            // Fix: spin-poll EnumDisplayDevicesW for an MttVDD entry whose
            // StateFlags has DISPLAY_DEVICE_ATTACHED_TO_DESKTOP (0x1) set.
            // That flag is set by DWM exactly when the device is committed to
            // the active desktop and is ready for ChangeDisplaySettingsExW.
            // Capture the device name from that entry — it's the CURRENT GDI
            // name after the EXTEND, which may differ from `virtual_device`.
            let settle_deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
            let mut settled_name: Option<String> = None;
            loop {
                if let Some(name) = Self::find_vdd_attached_to_desktop() {
                    println!("✅ VDD attached to desktop as {} — proceeding with force_resolution", name);
                    settled_name = Some(name);
                    break;
                }
                if std::time::Instant::now() >= settle_deadline {
                    println!("⚠️  VDD not attached to desktop after 10 s — falling back to {virtual_device}");
                    break;
                }
                std::thread::sleep(std::time::Duration::from_millis(200));
            }
            if let Some(ref new_name) = settled_name {
                if *new_name != virtual_device {
                    println!("🔄 VDD GDI name changed: {virtual_device} → {new_name}");
                }
                virtual_device = new_name.clone();
            }
        } else {
            println!("⚠️  SDC_TOPOLOGY_EXTEND failed (error {ext_status}) — force_resolution may not work on a disconnected VDD");
        }
        Self::force_resolution(&virtual_device, width, height, refresh_hz);
        Self::wait_for_display_resolution(&virtual_device, width, height);

        // Atomic primary promotion + physical path deactivation in a single
        // SetDisplayConfig call. If the VDD is not yet visible in the active
        // CCD paths (e.g. topology commit still in flight), retry once after
        // a 1 s settle — the same window that blocked force_resolution above.
        let headless_ok = match Self::set_primary_and_deactivate_others(&virtual_device) {
            Ok(()) => {
                println!("🖥️  {virtual_device} ({width}x{height}@{refresh_hz}Hz) atomically set as primary — physical paths deactivated (true headless)");
                true
            }
            Err(e) => {
                println!("⚠️  Atomic headless transition failed: {e} — retrying after 1 s");
                std::thread::sleep(std::time::Duration::from_secs(1));
                match Self::set_primary_and_deactivate_others(&virtual_device) {
                    Ok(()) => {
                        println!("🖥️  {virtual_device} ({width}x{height}@{refresh_hz}Hz) set as primary (retry succeeded)");
                        true
                    }
                    Err(e2) => {
                        println!("⚠️  Atomic headless transition still failed after retry: {e2} — stream may not be fully isolated");
                        false
                    }
                }
            }
        };
        let _ = headless_ok; // non-fatal — stream continues even if headless isolation failed

        // Re-snap the resolution: SDC_ALLOW_CHANGES in set_primary_and_deactivate_others
        // can silently select a different mode (often the 800x600 failsafe) even
        // though configure_mode already wrote the correct entry into vdd_settings.xml.
        Self::force_resolution(&virtual_device, width, height, refresh_hz);

        // Wait for the mode to stabilise so the DXGI rebind below sees the
        // correct DesktopCoordinates rather than a transient resolution.
        Self::wait_for_display_resolution(&virtual_device, width, height);

        // Arm the process-death safety net: if Nova is terminated from here on
        // (console close, logoff, OS shutdown, WM_ENDSESSION), the shutdown
        // hooks call emergency_restore_for_shutdown() which re-applies this
        // exact snapshot synchronously before the process is allowed to die.
        // Skipped when `keep_existing_snapshot` — see the guard above.
        if !keep_existing_snapshot {
            *EMERGENCY_SNAPSHOT.lock().unwrap() = Some(EmergencySnapshot {
                topology: saved_topology.clone(),
                device_name: virtual_device.clone(),
            });
            self.saved_topology = Some(saved_topology);
        }
        EMERGENCY_FIRED.store(false, std::sync::atomic::Ordering::SeqCst);

        self.active_device_name = Some(virtual_device);
        self.active_resolution = Some((width, height));
        self.active = true;
        self.suspended_since = None;

        Ok(())
    }

    /// Reverses [`activate_for_stream`]. Safe to call even if activation
    /// partially failed (each step checks `self.active`/`Option`s and
    /// no-ops if its corresponding setup step didn't happen).
    ///
    /// Steps:
    ///   1. [`restore_topology`]`(self.saved_topology, self.active_device_name)`
    ///      — re-applies the exact pre-activation path/mode array, forcing
    ///      the virtual display's path inactive regardless of what it was
    ///      doing beforehand (see [`restore_topology`] doc comment).
    ///      `Root\MttVDD` itself stays enabled — [`ensure_enabled_at_boot`]
    ///      made enable/disable a boot-time-only operation.
    ///   2. (moved out — Phase 15.1) The default audio endpoint restore is
    ///      owned by `crate::audio` (claim-once via the manager's
    ///      `stop_and_release`, which lib.rs runs when the session ends,
    ///      BEFORE this deactivation) — restoring to the endpoint armed
    ///      *before* launch rather than letting Windows guess (which lands on
    ///      the NVIDIA HDMI endpoint once the virtual display's audio device
    ///      has appeared).
    ///   3. Clear `saved_topology` / `active_device_name`,
    ///      `self.active = false`.
    pub fn deactivate_after_stream(&mut self) -> Result<(), String> {
        if !self.active {
            return Ok(());
        }

        // Disarm the process-death safety net. If emergency_restore_for_shutdown
        // already claimed the snapshot AND performed the restore (we are on the
        // graceful teardown path of a shutdown the emergency handler beat us
        // to), skip the display/audio mutations — re-applying them against the
        // already-restored desktop would only churn the topology during the
        // OS's shutdown time budget.
        let claimed = EMERGENCY_SNAPSHOT.lock().unwrap().take();
        if claimed.is_none() && EMERGENCY_FIRED.load(std::sync::atomic::Ordering::SeqCst) {
            println!("🖥️  Emergency restore already ran — skipping duplicate teardown");
            self.saved_topology = None;
            self.active_device_name = None;
            self.active_resolution = None;
            self.active = false;
            self.suspended_since = None;
            return Ok(());
        }

        let mut error: Option<String> = None;

        // Force-disable Advanced Color unconditionally before restoring topology.
        // Must happen while the VDD is still the active primary — after
        // restore_topology the CCD path is deactivated and find_target_for_device_name
        // returns an error. The idempotency guard in set_active_display_hdr is
        // deliberately bypassed here: Windows auto-enables Advanced Color when
        // the VDD devnode comes online (HDRPlus=true in EDID), so the guarded path
        // may believe it is "already disabled" while the display pipeline is still
        // in FP16 mode. Calling set_advanced_color_raw directly guarantees that
        // the VDD reverts to BGRA8 SDR regardless of cached state.
        if let Some(device_name) = self.active_device_name.as_deref() {
            match Self::find_target_for_device_name(device_name) {
                Ok((adapter_id, target_id)) => {
                    match Self::set_advanced_color_raw(adapter_id, target_id, false) {
                        Ok(()) => println!("🎨 Advanced Color force-disabled — VDD returning to SDR baseline"),
                        Err(e) => println!("⚠️  Advanced Color force-disable on teardown ({device_name}): {e}"),
                    }
                }
                Err(e) => println!("⚠️  Advanced Color teardown: cannot locate VDD target ({e}) — continuing"),
            }
        }

        if let Some(saved) = self.saved_topology.take() {
            match Self::restore_topology(&saved, self.active_device_name.as_deref()) {
                Ok(()) => println!("🖥️  Restored the original display topology — virtual display detached"),
                Err(e) => {
                    println!("⚠️  Failed to restore the original display topology: {e}");
                    error = Some(e);
                }
            }
        }

        // Settle: let DWM commit the restored CCD path coordinates before the
        // VDD devnode disappears from the hardware tree. Removing the devnode
        // while SetDisplayConfig's internal path evaluation is still in flight
        // causes a race where the path entry is invalidated mid-transaction,
        // which is the root cause of Error 87 on subsequent topology queries.
        std::thread::sleep(std::time::Duration::from_millis(250));

        // Hardware-disable the devnode after topology is restored.
        // Physical paths are already active again at this point, so disabling
        // the VDD devnode here is safe — there is no active display that
        // references it. The disable ensures the VDD is hardware-dormant for
        // the idle period between sessions and survives a crash: if the
        // process is killed before this line runs, ensure_enabled_at_boot on
        // the next reboot will cycle the devnode and re-run
        // isolate_virtual_display_at_boot, repairing the CCD database entry.
        if let Err(e) = self.set_enabled(false) {
            println!("⚠️  Could not hardware-disable VDD devnode on stream end: {e}");
            error.get_or_insert(e);
        } else {
            println!("🕶️  Root\\MttVDD devnode hardware-disabled — dormant until next client connect");
        }

        // The disable above turns this session's virtual monitor into a
        // non-present ("phantom") monitor devnode. Remove it (and any left
        // over from crashed sessions) so ghost "Generic Monitor (VDD by MTT)"
        // entries don't stack up in Device Manager / the CCD database with
        // every stream.
        match Self::cleanup_phantom_monitors() {
            Ok(0) => {}
            Ok(n) => println!("🧹 Removed {n} phantom virtual-monitor devnode(s)"),
            Err(e) => println!("⚠️  Phantom virtual-monitor cleanup: {e}"),
        }

        // LAST word on the display: the topology restore above puts the
        // physical path back but lets Windows choose the mode, and the devnode
        // disable + phantom sweep can disturb it again afterwards. Measured
        // outcome without this: a 2560x1440 monitor returning at 1024x768 while
        // the log said the restore succeeded.
        self.reassert_physical_baseline("stream teardown");

        // Audio endpoint restore: owned by crate::audio (Phase 15.1). lib.rs
        // stops the audio session (which performs the claim-once restore)
        // before deactivating the display, so by this point the default
        // output is already back on the pre-stream speaker.

        self.active_device_name = None;
        self.active_resolution = None;
        self.active = false;
        self.suspended_since = None;

        match error {
            Some(e) => Err(e),
            None => Ok(()),
        }
    }

    /// Try to re-use the display a detached session left behind, instead of
    /// building it again.
    ///
    /// `activate_for_stream` is not a cheap call and was never meant to be: it
    /// rewrites `vdd_settings.xml`, checks and possibly cycles the devnode,
    /// waits for the monitor to appear in GDI enumeration, snapshots the CCD
    /// database, and commits a topology change — seconds of work, during which
    /// the physical desktop visibly rearranges. Paying that to arrive at the
    /// arrangement already on screen is pure latency at exactly the moment a
    /// returning user is watching for the picture.
    ///
    /// ## What is verified, and why it is READ rather than assumed
    ///
    /// `self.active_resolution` records what this process last *asked* for. That
    /// is not evidence of what the display is *doing*: Windows re-derives modes
    /// on its own schedule, `SDC_ALLOW_CHANGES` lets `SetDisplayConfig`
    /// substitute a mode it prefers, and PnP settles asynchronously after the
    /// call that triggered it returns — the exact family of failures that had a
    /// 2560x1440 monitor coming back at 1024x768 while the log reported success
    /// (see the PhysicalMode section). So the committed mode is queried back out
    /// of CCD (`QDC_ONLY_ACTIVE_PATHS`, the live topology, never the database)
    /// and compared to what the session needs.
    ///
    /// Anything unknown counts as a mismatch. Falling through to the full
    /// activation is always safe — it is what every session did before this
    /// existed — whereas guessing wrong hands the client a stream of a display
    /// that is not the shape it was promised.
    ///
    /// Size must match exactly. Refresh is compared with the same ±1 Hz
    /// tolerance [`PhysicalMode::matches`] uses, because Windows reports the
    /// rational timing it actually programmed (59.951 Hz for a "60 Hz" mode) and
    /// an exact test would reject every single resume.
    ///
    /// ## Scope
    ///
    /// Only ever succeeds within one Worker's lifetime: a respawned Worker's
    /// `VirtualDisplay` is a fresh object with `active == false`, so a session
    /// resumed across a sign-out correctly takes the full path. That is the
    /// right split — after a session change the display state genuinely does
    /// need rebuilding, and this is the case where it genuinely does not.
    pub fn resume_suspended(&mut self, width: u32, height: u32, refresh_hz: u32) -> Resume {
        if !self.active {
            return Resume::Mismatch("no virtual display is up".to_string());
        }
        // A display that is not suspended belongs to a session that is still
        // running. Re-using it would mean two sessions sharing one display
        // without either being told, so the full path — which knows how to
        // re-point it — handles that case.
        if self.suspended_since.is_none() {
            return Resume::Mismatch("virtual display is in use, not detached".to_string());
        }
        let Some(device) = self.active_device_name.clone() else {
            return Resume::Mismatch("virtual display has no GDI name".to_string());
        };

        let Some((live_w, live_h)) = Self::query_ccd_source_size(&device) else {
            return Resume::Mismatch(format!("{device} is not in the active topology"));
        };
        if (live_w, live_h) != (width, height) {
            return Resume::Mismatch(format!(
                "{device} is committed at {live_w}x{live_h}, session needs {width}x{height}"
            ));
        }

        let Some(live_hz) = Self::query_ccd_target_refresh(&device) else {
            return Resume::Mismatch(format!("{device}'s committed refresh rate is unreadable"));
        };
        if (live_hz - refresh_hz as f64).abs() > 1.0 {
            return Resume::Mismatch(format!(
                "{device} is committed at {live_hz:.3} Hz, session needs {refresh_hz} Hz"
            ));
        }

        // Verified. Clearing the suspension is the only mutation this makes —
        // it stops the grace clock's local counterpart and marks the display as
        // belonging to a live session again.
        self.suspended_since = None;
        self.active_resolution = Some((width, height));
        println!(
            "⚡ Reclaimed the detached virtual display {device} at {width}x{height}@{refresh_hz}Hz \
             (verified committed {live_w}x{live_h}@{live_hz:.3}Hz) — skipping activation"
        );
        Resume::Reused
    }


    /// Re-mode the live virtual display in place, without rebuilding it.
    ///
    /// `activate_for_stream`'s small sibling, for exactly one caller: an Echo
    /// client changing resolution mid-session. The full activation path saves
    /// topology, may cycle the devnode, waits for GDI enumeration and commits a
    /// topology change — seconds of visibly rearranging desktop to arrive at the
    /// arrangement it already had, in a different size. All of that is about
    /// bringing a display *into existence*; here the display exists and only its
    /// mode is wrong.
    ///
    /// **The driver's mode table is the constraint, not the CCD call.** MttVDD
    /// is an IddCx driver: it reads `vdd_settings.xml` when the devnode starts
    /// and never again, so `SetDisplayConfig` can only reach a mode the driver
    /// was already advertising at that moment. `configure_mode` still runs —
    /// it is what makes the mode reachable after the NEXT devnode start — but
    /// it cannot help this commit, and the read-back below is what turns
    /// "advertised nowhere" into an honest error instead of a success that
    /// changed nothing.
    pub fn reconfigure_active(
        &mut self,
        width: u32,
        height: u32,
        refresh_hz: u32,
    ) -> Result<(), String> {
        if !self.active {
            return Err("no virtual display is up".to_string());
        }
        let device = self
            .active_device_name
            .clone()
            .ok_or_else(|| "virtual display has no GDI name".to_string())?;

        // Already there? Change nothing. A client re-asserting the mode it
        // already has is ordinary (a reconnect replays its preference), and
        // re-committing a topology costs a visible flicker for no gain.
        if let (Some((w, h)), Some(hz)) = (
            Self::query_ccd_source_size(&device),
            Self::query_ccd_target_refresh(&device),
        ) {
            if (w, h) == (width, height) && (hz - refresh_hz as f64).abs() <= 1.0 {
                self.active_resolution = Some((width, height));
                println!("🖥️  {device} is already at {width}x{height}@{refresh_hz}Hz — nothing to do");
                return Ok(());
            }
        }

        if let Err(e) = self.configure_mode(width, height, refresh_hz) {
            println!("⚠️  Could not record {width}x{height}@{refresh_hz}Hz in vdd_settings.xml: {e}");
        }

        Self::force_resolution(&device, width, height, refresh_hz);
        Self::wait_for_display_resolution(&device, width, height);

        // Read back; never trust. `force_resolution` passes SDC_ALLOW_CHANGES,
        // which lets Windows substitute a mode and still return success — the
        // same false success that had a 2560x1440 monitor come back at
        // 1024x768 while the log said it had worked.
        match Self::query_ccd_source_size(&device) {
            Some((w, h)) if (w, h) == (width, height) => {
                self.active_resolution = Some((width, height));
                let committed = Self::query_ccd_target_refresh(&device).unwrap_or(0.0);
                println!(
                    "🖥️  {device} re-moded live to {width}x{height} \
                     (committed refresh {committed:.0}Hz)"
                );
                Ok(())
            }
            Some((w, h)) => Err(format!(
                "{device} stayed at {w}x{h} — the driver is not advertising \
                 {width}x{height}@{refresh_hz}Hz in this devnode generation. It is in \
                 vdd_settings.xml now, so the next activation can reach it."
            )),
            None => Err(format!("{device} left the active topology during the mode change")),
        }
    }
    /// Is the virtual display currently activated for a stream?
    ///
    /// Read by `apply_configure_start` on the Desktop path: app 1 mirrors the
    /// physical monitor, and it cannot do that while the VDD holds the desktop
    /// — so a live VDD there has to be released, not merely not-activated.
    pub fn is_active(&self) -> bool {
        self.active
    }

    /// GDI device name (`\\.\DISPLAYn`) of the virtual monitor, once
    /// [`activate_for_stream`] has run. Used by the capture re-hook
    /// (`rebind_capture_and_encoder` in lib.rs) to pick the right
    /// `IDXGIOutput`.
    pub fn active_device_name(&self) -> Option<&str> {
        self.active_device_name.as_deref()
    }

    /// One display as the Worker sees it — the unit of the inventory the
    /// Master needs in order to offer Echo a targetable list of seats.
    ///
    /// Deliberately a `virtual_display`-owned type rather than the IPC wire
    /// struct: this module knows CCD, not the pipe format, and `lib.rs`
    /// converts — the same layering `NegotiatedParams` → `ConfigureStart`
    /// already uses.
    ///
    /// Only the **Worker** can produce this. `QueryDisplayConfig` reports the
    /// display state of the *calling session*, so the Master (Session 0) would
    /// enumerate its own headless desktop and confidently report monitors that
    /// nobody is looking at.
    pub fn enumerate_displays(&self) -> Vec<DisplayInfo> {
        let Ok((paths, modes)) = Self::query_active_topology() else {
            return Vec::new();
        };
        let vdd_name = Self::find_virtual_display_device_name();
        let mut out: Vec<DisplayInfo> = Vec::new();

        for path in &paths {
            if path.flags & DISPLAYCONFIG_PATH_ACTIVE == 0 {
                continue;
            }
            let adapter_id = path.sourceInfo.adapterId;
            let source_id = path.sourceInfo.id;
            let Some(device_name) = Self::gdi_device_name_for_source(adapter_id, source_id) else {
                continue;
            };
            // A clone/duplicate topology puts two active paths on one source;
            // the seat is the source, so keep the first and skip repeats.
            if out.iter().any(|d| d.device_name.eq_ignore_ascii_case(&device_name)) {
                continue;
            }

            // Geometry comes from the SOURCE mode (what the desktop is
            // actually rendering at) rather than the target's signal mode,
            // which is what the capture layer sees.
            let mut width = 0u32;
            let mut height = 0u32;
            let mut is_primary = false;
            for m in &modes {
                if m.infoType == DISPLAYCONFIG_MODE_INFO_TYPE_SOURCE
                    && m.adapterId.HighPart == adapter_id.HighPart
                    && m.adapterId.LowPart == adapter_id.LowPart
                    && m.id == source_id
                {
                    let sm = unsafe { &m.Anonymous.sourceMode };
                    width = sm.width;
                    height = sm.height;
                    // The primary is by definition the display whose source
                    // origin is the desktop origin.
                    is_primary = sm.position.x == 0 && sm.position.y == 0;
                    break;
                }
            }
            if width == 0 || height == 0 {
                continue; // no committed source mode — not a usable seat
            }

            let num = path.targetInfo.refreshRate.Numerator as f64;
            let den = path.targetInfo.refreshRate.Denominator as f64;
            let refresh_hz = if num > 0.0 && den > 0.0 {
                (num / den).round() as u32
            } else {
                0
            };

            let (hdr_capable, hdr_active) =
                Self::query_advanced_color_info(adapter_id, path.targetInfo.id)
                    .unwrap_or((false, false));

            let is_virtual = vdd_name
                .as_deref()
                .is_some_and(|v| v.eq_ignore_ascii_case(&device_name));

            out.push(DisplayInfo {
                label: Self::display_label(&device_name).unwrap_or_else(|| device_name.clone()),
                device_name,
                width,
                height,
                refresh_hz,
                is_primary,
                is_virtual,
                hdr_active,
                hdr_capable,
            });
        }
        out
    }

    // ── Physical-mode baseline: capture, then push back ───────────────────

    /// Record every physical display's committed mode as the state to return
    /// the desktop to. Call before touching the topology — see the
    /// `PhysicalMode` section header for the measurement that motivates this.
    ///
    /// Reads the COMMITTED topology (`QDC_ONLY_ACTIVE_PATHS` via
    /// [`Self::enumerate_displays`]), not the CCD database: the database is
    /// what the buggy restore was already trusting, and it is the thing that
    /// carries a previous session's guess forward.
    ///
    /// Refuses to record an empty set. That is the load-bearing guard: an
    /// empty set means no physical display is currently active — the desktop
    /// is already headless (an orphaned VDD from a killed Worker, or a second
    /// `activate_for_stream` over a live session) — and overwriting a good
    /// baseline with "nothing" would leave the next teardown with nothing to
    /// assert, which is precisely the pre-fix behaviour. Same reasoning as
    /// `activate_for_stream`'s `keep_existing_snapshot` guard.
    ///
    /// What it deliberately does NOT do is second-guess the operator. Whatever
    /// the physical monitor was set to before the stream is what gets restored,
    /// including a deliberately non-native mode. The consequence worth knowing:
    /// if a display is already sitting at a wrong mode when the baseline is
    /// taken, that wrong mode becomes the baseline — so the logged line below
    /// prints exactly what was captured.
    pub fn capture_physical_baseline(&self, reason: &str) {
        let physical: Vec<PhysicalMode> = self
            .enumerate_displays()
            .into_iter()
            .filter(|d| !d.is_virtual && d.width > 0 && d.height > 0)
            .map(|d| PhysicalMode {
                device: d.device_name,
                width: d.width,
                height: d.height,
                refresh_hz: d.refresh_hz,
            })
            .collect();

        if physical.is_empty() {
            println!(
                "📸 Physical-mode baseline ({reason}): no active physical display right now \
                 (already headless) — keeping the previously captured baseline"
            );
            return;
        }

        let summary = physical
            .iter()
            .map(|m| format!("{} {}x{}@{}Hz", m.device, m.width, m.height, m.refresh_hz))
            .collect::<Vec<_>>()
            .join(", ");
        println!("📸 Physical-mode baseline ({reason}): {summary}");

        // A CHANGED baseline is worth a second line, because there are two very
        // different reasons for it and only the log can tell them apart later:
        // the operator chose a new resolution (adopt it, correct), or a
        // previous Nova exited without restoring the mode and this capture is
        // adopting its damage (wrong, and it would then be restored forever).
        // The guard above catches the common shape of the second case — an
        // orphaned headless desktop has no physical path to capture at all —
        // but a host that died AFTER re-lighting the monitor at the wrong mode
        // leaves nothing to distinguish it from a deliberate change. Print
        // both, so "when did my desktop become 1024x768" is answerable.
        let previous = Self::physical_baseline();
        if !previous.is_empty() && previous != physical {
            let before = previous
                .iter()
                .map(|m| format!("{} {}x{}@{}Hz", m.device, m.width, m.height, m.refresh_hz))
                .collect::<Vec<_>>()
                .join(", ");
            println!(
                "📸 Baseline changed from [{before}] — if that is not a resolution YOU chose, \
                 a previous session left the desktop this way; set it back in Display Settings \
                 and the next capture will record the right one"
            );
        }

        if let Ok(mut guard) = PHYSICAL_BASELINE.lock() {
            *guard = physical.clone();
        }
        // Persisted because the process that restores is often not the process
        // that captured — see the section header.
        if let Err(e) = std::fs::write(display_baseline_file(), serialize_baseline(&physical)) {
            println!("⚠️  Could not persist the physical-mode baseline ({e}) — an in-place \
                teardown still restores it, a Worker respawn will not");
        }
    }

    /// The baseline to restore to: this process's copy, else the persisted one
    /// (which is then adopted, so a respawned Worker reads the file once).
    fn physical_baseline() -> Vec<PhysicalMode> {
        if let Ok(guard) = PHYSICAL_BASELINE.lock() {
            if !guard.is_empty() {
                return guard.clone();
            }
        }
        let Ok(text) = std::fs::read_to_string(display_baseline_file()) else {
            return Vec::new();
        };
        let parsed = parse_baseline(&text);
        if !parsed.is_empty() {
            if let Ok(mut guard) = PHYSICAL_BASELINE.lock() {
                *guard = parsed.clone();
            }
        }
        parsed
    }

    /// Push the cached physical mode(s) back after the topology has been
    /// restored — the second half of the fix.
    ///
    /// Runs AFTER the devnode disable and phantom sweep rather than straight
    /// after `restore_topology`, because both of those also mutate the display
    /// tree and either can be what knocks the mode loose; asserting last means
    /// the last word on the mode is Nova's.
    ///
    /// ## Why this watches instead of checking once
    ///
    /// The first version checked, found the mode correct, and returned — and
    /// the monitor was at 1024x768 seconds later (live, 2026-08-17: the
    /// teardown logged no restore at all because nothing was wrong yet, the
    /// Worker exited, and the replacement Worker's startup capture found
    /// 1024x768). Disabling the VDD devnode and removing its phantom monitor
    /// are PnP operations: Windows re-evaluates the display tree
    /// asynchronously, and it can re-pick the physical mode after both calls
    /// have returned. A single read races that, and losing the race silently
    /// poisons the next capture.
    ///
    /// So this holds the desktop to the baseline for a bounded window, and only
    /// leaves once the mode has read correct twice in a row — i.e. once Windows
    /// has stopped moving it. Cheap in the common case (one extra query and one
    /// 250 ms sleep) and bounded well inside the service's 6 s stop grace.
    ///
    /// Per display, per pass: skip unless it is active AND its committed mode
    /// differs from the baseline, then re-apply via [`Self::force_resolution`]
    /// — which already invalidates the target-mode index, the Phase 14.4 lesson
    /// without which a refresh-rate change is silently ignored while returning
    /// success — and re-read to say plainly whether it took.
    pub fn reassert_physical_baseline(&self, context: &str) {
        /// Longest this will hold the desktop to the baseline. Long enough for
        /// a devnode disable plus a phantom removal to settle, short enough to
        /// leave room inside `HOST_GRACEFUL_EXIT_MS` for the rest of teardown.
        const SETTLE_WINDOW: std::time::Duration = std::time::Duration::from_millis(2000);
        const STEP: std::time::Duration = std::time::Duration::from_millis(250);
        /// Consecutive clean reads that count as "Windows has stopped moving
        /// it". Two, because one is exactly what the first version trusted.
        const STABLE_PASSES: u32 = 2;

        let baseline = Self::physical_baseline();
        if baseline.is_empty() {
            println!(
                "🖥️  No physical-mode baseline recorded yet ({context}) — leaving the mode to \
                 Windows this once; the next stream captures one"
            );
            return;
        }

        let deadline = std::time::Instant::now() + SETTLE_WINDOW;
        let mut clean_passes = 0u32;
        let mut corrections = 0u32;
        let mut announced_absent = false;
        let mut last_seen: Vec<(String, u32, u32, u32)> = Vec::new();

        loop {
            let live = self.enumerate_displays();
            let mut all_matched = true;
            last_seen.clear();

            for want in &baseline {
                let Some(now) = live
                    .iter()
                    .find(|d| d.device_name.eq_ignore_ascii_case(&want.device))
                else {
                    // Absent counts as NOT settled, and that distinction was
                    // also measured: a teardown logged "not in the active
                    // topology — skipped" because `restore_topology` had only
                    // just run and the physical path had not come back yet
                    // (live, 2026-08-17). Treating that as "all clear" is how
                    // the check misses the mode entirely. Keep watching until
                    // it reappears — or until the deadline, if the monitor is
                    // genuinely gone (off, unplugged, renumbered), which costs
                    // one bounded wait and asserts nothing.
                    if !announced_absent {
                        println!(
                            "🖥️  Physical-mode restore ({context}): {} is not in the active \
                             topology yet — waiting for it",
                            want.device
                        );
                    }
                    all_matched = false;
                    continue;
                };
                last_seen.push((want.device.clone(), now.width, now.height, now.refresh_hz));

                if want.matches(now.width, now.height, now.refresh_hz) {
                    continue;
                }
                all_matched = false;
                corrections += 1;
                println!(
                    "🖥️  Physical-mode restore ({context}): {} is at {}x{}@{}Hz, restoring \
                     {}x{}@{}Hz",
                    want.device, now.width, now.height, now.refresh_hz,
                    want.width, want.height, want.refresh_hz,
                );
                Self::force_resolution(&want.device, want.width, want.height, want.refresh_hz);
            }
            announced_absent = true;

            if all_matched {
                clean_passes += 1;
                if clean_passes >= STABLE_PASSES {
                    break;
                }
            } else {
                clean_passes = 0;
            }
            if std::time::Instant::now() >= deadline {
                break;
            }
            std::thread::sleep(STEP);
        }

        // No false success: this whole bug was a restore that reported success
        // with the wrong mode on the glass, so the verdict quotes what the OS
        // last reported rather than what was asked for. Silent when nothing
        // needed correcting — the quiet path stays quiet.
        if corrections == 0 {
            // Nothing needed correcting. If the display never showed up at all
            // the wait above already said so once; either way there is nothing
            // to report.
            return;
        }
        let settled = clean_passes >= STABLE_PASSES;
        for (device, w, h, hz) in &last_seen {
            if settled {
                println!("✅ {device} holding at {w}x{h}@{hz}Hz after {corrections} correction(s)");
            } else {
                println!(
                    "⚠️  {device} is at {w}x{h}@{hz}Hz and still moving after {}ms — Windows kept \
                     re-picking the mode, or the baseline mode is no longer supported (monitor or \
                     cable changed?). Set it once in Display Settings and the next stream captures \
                     the new baseline.",
                    SETTLE_WINDOW.as_millis()
                );
            }
        }
    }

    /// The monitor's human-readable device string (`EnumDisplayDevicesW`'s
    /// `DeviceString` for the adapter behind a GDI device name), e.g.
    /// "NVIDIA GeForce RTX 4090". `None` if the name doesn't enumerate.
    fn display_label(device_name: &str) -> Option<String> {
        unsafe {
            let mut index = 0u32;
            loop {
                let mut device = DISPLAY_DEVICEW {
                    cb: std::mem::size_of::<DISPLAY_DEVICEW>() as u32,
                    ..Default::default()
                };
                if !EnumDisplayDevicesW(PCWSTR::null(), index, &mut device, 0).as_bool() {
                    return None;
                }
                let name = String::from_utf16_lossy(&device.DeviceName)
                    .trim_end_matches('\0')
                    .to_string();
                if name.eq_ignore_ascii_case(device_name) {
                    let label = String::from_utf16_lossy(&device.DeviceString)
                        .trim_end_matches('\0')
                        .trim()
                        .to_string();
                    return (!label.is_empty()).then_some(label);
                }
                index += 1;
            }
        }
    }

    /// Record that the VDD is now idle-but-active (client disconnected
    /// without `/cancel`). No-op if not currently active, or if already
    /// marked (idempotent — lib.rs's idle loop may call this repeatedly).
    /// See [`Self::suspended_since`] for why this exists.
    pub fn mark_suspended(&mut self) {
        if self.active && self.suspended_since.is_none() {
            self.suspended_since = Some(Instant::now());
        }
    }

    /// Seconds since [`Self::mark_suspended`] was called, if the VDD is
    /// currently idle-but-active. `None` while streaming, while fully torn
    /// down, or before the first idle tick has had a chance to mark it.
    pub fn suspended_idle_secs(&self) -> Option<u64> {
        self.suspended_since.map(|t| t.elapsed().as_secs())
    }

    /// `(width, height)` of the mode [`activate_for_stream`] requested, once
    /// it has run. Used by the steady-state DXGI rebind in lib.rs's `run()`
    /// to pass `expected_size` to
    /// [`crate::capture::DesktopCapturer::rebind`].
    #[allow(dead_code)]
    pub fn active_resolution(&self) -> Option<(u32, u32)> {
        self.active_resolution
    }

    /// Enables or disables Windows Advanced Color (HDR10 / scRGB rendering) on
    /// the currently-active VDD output using `DisplayConfigSetDeviceInfo` with
    /// `DISPLAYCONFIG_DEVICE_INFO_SET_ADVANCED_COLOR_STATE` (type value 10).
    ///
    /// When enabled, Windows switches the VDD's frame buffer to
    /// `DXGI_FORMAT_R16G16B16A16_FLOAT` (linear scRGB). The shim's
    /// `InitColorConversion(is_hdr=true)` VP path (`FP16 scRGB → P010 BT.2020 PQ`)
    /// then has the correct HDR source data to feed NVENC's P010 input surface.
    ///
    /// This triggers `DXGI_ERROR_ACCESS_LOST` on the existing duplication handle —
    /// the capture loop's ACCESS_LOST handler re-creates the duplication in the new
    /// (HDR / FP16) color mode automatically, so no explicit rebind is needed here.
    ///
    /// Best-effort: logs success or failure and never panics. The VDD may not
    /// support Advanced Color (e.g. MttVDD versions that don't expose HDR modes);
    /// in that case the encoder will fall back to encoding BGRA8 as HEVC Main10
    /// which produces incorrect (over-bright) colors but doesn't crash.
    /// Returns whether the active VDD output reports `advancedColorSupported` via
    /// the CCD `GET_ADVANCED_COLOR_INFO` query (type=9).
    ///
    /// Requires `HDRPlus=true` in `vdd_settings.xml` (patched at boot by
    /// [`ensure_hdr_options`]) so the driver advertises HDR10 in its EDID.
    /// Without it the query returns `advancedColorSupported=false`.
    ///
    /// All shipping MttVDD releases (including 25.7.23) use `IddCx0102` (IddCx 1.2),
    /// which does not implement IddCx Advanced Color callbacks. Calling
    /// `SET_ADVANCED_COLOR_STATE` on an already-HDR display (Windows may auto-enable
    /// Advanced Color when the VDD EDID declares HDR10 capability) triggers a
    /// spurious re-initialization storm. [`set_active_display_hdr`] guards against
    /// this with an idempotency check — it skips the SET call if the display is
    /// already in the desired state.
    pub fn is_advanced_color_supported(&self) -> bool {
        let Some(device_name) = self.active_device_name.as_deref() else {
            return false;
        };
        let Ok((adapter_id, target_id)) = Self::find_target_for_device_name(device_name) else {
            return false;
        };
        let Some((supported, enabled)) = Self::query_advanced_color_info(adapter_id, target_id) else {
            return false;
        };
        println!("🔍 VDD Advanced Color on {device_name}: supported={supported}, enabled={enabled}");
        supported
    }

    /// Queries `DISPLAYCONFIG_GET_ADVANCED_COLOR_INFO` (type=9) for the given
    /// CCD target. Returns `(advancedColorSupported, advancedColorEnabled)` from
    /// the bitfield union, or `None` if the API call fails.
    ///
    /// The full `DISPLAYCONFIG_GET_ADVANCED_COLOR_INFO` struct (wingdi.h) is:
    ///   header (20 bytes) + value u32 + colorEncoding u32 + bitsPerColorChannel u32
    /// All fields must be present so the `size` field in the header matches.
    fn query_advanced_color_info(adapter_id: LUID, target_id: u32) -> Option<(bool, bool)> {
        #[repr(C)]
        struct GetAdvancedColorInfo {
            header:                DISPLAYCONFIG_DEVICE_INFO_HEADER,
            value:                 u32, // bits: 0=supported, 1=enabled, 2=wideColorEnforced, 3=forceDisabled
            color_encoding:        u32, // DISPLAYCONFIG_COLOR_ENCODING enum
            bits_per_color_channel: u32,
        }
        let mut info = GetAdvancedColorInfo {
            header: DISPLAYCONFIG_DEVICE_INFO_HEADER {
                r#type: DISPLAYCONFIG_DEVICE_INFO_TYPE(9i32), // GET_ADVANCED_COLOR_INFO
                size:   std::mem::size_of::<GetAdvancedColorInfo>() as u32,
                adapterId: adapter_id,
                id:        target_id,
            },
            value: 0,
            color_encoding: 0,
            bits_per_color_channel: 0,
        };
        let ret = unsafe {
            DisplayConfigGetDeviceInfo(
                &mut info.header as *mut DISPLAYCONFIG_DEVICE_INFO_HEADER,
            )
        };
        if ret != 0 {
            println!("⚠️  GET_ADVANCED_COLOR_INFO failed: error {ret}");
            return None;
        }
        Some(((info.value & 1) != 0, (info.value & 2) != 0))
    }

    /// Shared helper: walk active CCD paths and return the (adapterId, targetId)
    /// for the path whose source GDI device name matches `device_name`.
    fn find_target_for_device_name(device_name: &str) -> Result<(LUID, u32), String> {
        unsafe {
            let mut n_paths: u32 = 0;
            let mut n_modes: u32 = 0;
            let e = GetDisplayConfigBufferSizes(QDC_ONLY_ACTIVE_PATHS, &mut n_paths, &mut n_modes);
            if e.0 != 0 { return Err(format!("GetDisplayConfigBufferSizes: {}", e.0)); }

            let mut paths = vec![DISPLAYCONFIG_PATH_INFO::default(); n_paths as usize];
            let mut modes = vec![DISPLAYCONFIG_MODE_INFO::default(); n_modes as usize];
            let e = QueryDisplayConfig(QDC_ONLY_ACTIVE_PATHS,
                &mut n_paths, paths.as_mut_ptr(),
                &mut n_modes, modes.as_mut_ptr(), None);
            if e.0 != 0 { return Err(format!("QueryDisplayConfig: {}", e.0)); }

            for path in &paths[..n_paths as usize] {
                let mut src: DISPLAYCONFIG_SOURCE_DEVICE_NAME = std::mem::zeroed();
                src.header = DISPLAYCONFIG_DEVICE_INFO_HEADER {
                    r#type: DISPLAYCONFIG_DEVICE_INFO_GET_SOURCE_NAME,
                    size: std::mem::size_of::<DISPLAYCONFIG_SOURCE_DEVICE_NAME>() as u32,
                    adapterId: path.sourceInfo.adapterId,
                    id: path.sourceInfo.id,
                };
                if DisplayConfigGetDeviceInfo(&mut src.header as *mut _ as *mut _) != 0 { continue; }
                let name = String::from_utf16_lossy(&src.viewGdiDeviceName);
                if name.trim_end_matches('\0').eq_ignore_ascii_case(device_name) {
                    return Ok((path.targetInfo.adapterId, path.targetInfo.id));
                }
            }
            Err(format!("No active path for {device_name}"))
        }
    }

    pub fn set_active_display_hdr(&self, enable: bool) -> Result<(), String> {
        let device_name = self.active_device_name.as_deref()
            .ok_or_else(|| "VDD not active — cannot set Advanced Color".to_string())?;

        let (adapter_id, target_id) = Self::find_target_for_device_name(device_name)
            .map_err(|e| format!("Cannot locate VDD target for Advanced Color: {e}"))?;

        // Idempotency guard: skip SET_ADVANCED_COLOR_STATE if the display is
        // already in the desired state. On IddCx 1.2 (all shipping MttVDD),
        // calling SET when the state is already correct triggers a spurious
        // ACCESS_LOST re-initialization storm (Windows may auto-enable Advanced
        // Color when the VDD EDID declares HDR10, so this guard fires often).
        if let Some((_supported, currently_enabled)) =
            Self::query_advanced_color_info(adapter_id, target_id)
        {
            if currently_enabled == enable {
                println!("✅ Advanced Color on {device_name} already {} — skipping SET",
                    if enable { "enabled" } else { "disabled" });
                return Ok(());
            }
        }

        Self::set_advanced_color_raw(adapter_id, target_id, enable).map(|()| {
            println!("🎨 Advanced Color (HDR) {} on {device_name}",
                if enable { "enabled → DXGI will provide FP16 scRGB frames" }
                else      { "disabled → DXGI back to BGRA8 SDR" });
        }).map_err(|e| {
            let msg = format!(
                "DisplayConfigSetDeviceInfo(SET_ADVANCED_COLOR_STATE={}) on {device_name} failed: {e}",
                enable as u8
            );
            println!("⚠️  {msg}");
            msg
        })
    }

    /// Forces a complete Advanced Color state cycle (SDR → HDR), bypassing the
    /// idempotency guard in [`set_active_display_hdr`].
    ///
    /// When the VDD devnode is re-enabled after a session (`HDRPlus=true` in
    /// the EDID), Windows auto-enables Advanced Color before any Nova code runs.
    /// A subsequent `set_active_display_hdr(true)` then hits the idempotency
    /// guard ("already enabled"), skips the SET call, and the MDCV/MaxCLL SEI
    /// metadata from the previous session is never refreshed — resulting in
    /// washed-out colours on Xbox reconnect.
    ///
    /// This method sends `SET_ADVANCED_COLOR_STATE=0` unconditionally, waits for
    /// the display to settle in SDR, then sends `SET_ADVANCED_COLOR_STATE=1` —
    /// guaranteeing a pristine MDCV/MaxCLL push regardless of the cached state.
    pub fn force_hdr_reconnect_cycle(&self) -> Result<(), String> {
        let device_name = self.active_device_name.as_deref()
            .ok_or_else(|| "VDD not active — cannot cycle Advanced Color".to_string())?;

        let (adapter_id, target_id) = Self::find_target_for_device_name(device_name)
            .map_err(|e| format!("HDR reconnect cycle: cannot locate VDD target: {e}"))?;

        // Force-disable regardless of reported state — clears Windows' cached
        // Advanced Color envelope from any previous session.
        let _ = Self::set_advanced_color_raw(adapter_id, target_id, false);
        println!("🔄 HDR reconnect: forced Advanced Color OFF (SDR flush) on {device_name}");

        // Allow the display pipeline to settle before re-enabling.
        std::thread::sleep(std::time::Duration::from_millis(150));

        // Force-enable — triggers a fresh MDCV/MaxCLL SEI sequence.
        Self::set_advanced_color_raw(adapter_id, target_id, true).map_err(|e| {
            format!("HDR reconnect: Advanced Color re-enable failed on {device_name}: {e}")
        })?;
        println!("🔄 HDR reconnect: Advanced Color force-re-enabled on {device_name} — fresh HDR10 metadata");

        Ok(())
    }

    /// Sends `DisplayConfigSetDeviceInfo(SET_ADVANCED_COLOR_STATE)` for the
    /// given (adapterId, targetId) with no idempotency guard. Shared by
    /// [`set_active_display_hdr`] (guarded path) and
    /// [`force_hdr_reconnect_cycle`] (bypass path).
    fn set_advanced_color_raw(adapter_id: LUID, target_id: u32, enable: bool) -> Result<(), String> {
        // DISPLAYCONFIG_SET_ADVANCED_COLOR_STATE layout (wingdi.h):
        //   DISPLAYCONFIG_DEVICE_INFO_HEADER  header;
        //   union { struct { UINT32 enableAdvancedColor:1; UINT32 reserved:31; }; UINT32 value; };
        // Type 10 = SET variant (type 9 = GET variant).
        #[repr(C)]
        struct SetAdvancedColorState {
            header: DISPLAYCONFIG_DEVICE_INFO_HEADER,
            value:  u32,
        }
        let req = SetAdvancedColorState {
            header: DISPLAYCONFIG_DEVICE_INFO_HEADER {
                r#type: DISPLAYCONFIG_DEVICE_INFO_TYPE(10i32),
                size:   std::mem::size_of::<SetAdvancedColorState>() as u32,
                adapterId: adapter_id,
                id:        target_id,
            },
            value: u32::from(enable),
        };
        let ret = unsafe {
            DisplayConfigSetDeviceInfo(
                &req.header as *const DISPLAYCONFIG_DEVICE_INFO_HEADER,
            )
        };
        if ret == 0 { Ok(()) } else {
            Err(format!("SET_ADVANCED_COLOR_STATE={} error {ret}", enable as u8))
        }
    }

    /// Re-snaps the already-active VDD to `width`×`height`@`refresh_hz`
    /// without touching CCD topology. Use when `activate_for_stream`'s
    /// `force_resolution` + `wait_for_display_resolution` timed out and the
    /// VDD settled at the wrong mode (e.g. 4K@120fps taking longer than 3 s
    /// to stabilise, leaving the VDD at 1080p). Calling this at connect time
    /// gives the VDD a second chance to reach the right mode before the
    /// capture and encoder are rebound.
    pub fn re_snap_resolution(&self, width: u32, height: u32, refresh_hz: u32) {
        if let Some(device) = self.active_device_name.as_deref() {
            println!("📐 VDD re-snap: forcing {device} → {width}x{height}@{refresh_hz}Hz");
            Self::force_resolution(device, width, height, refresh_hz);
            Self::wait_for_display_resolution(device, width, height);
        }
    }

    /// Polls until the CCD source mode for `device_name` reports `width`×`height`,
    /// or times out after 3 seconds.
    ///
    /// IddCx virtual displays (MttVDD) return 0×0 from
    /// `EnumDisplaySettingsW(ENUM_CURRENT_SETTINGS)` — the legacy GDI path
    /// has no visibility into IddCx modes. [`force_resolution`]'s
    /// `SetDisplayConfig(SDC_USE_SUPPLIED_DISPLAY_CONFIG)` call commits the
    /// new size to the CCD database immediately, so [`query_ccd_source_size`]
    /// usually returns the correct size on the first poll.
    fn wait_for_display_resolution(device_name: &str, width: u32, height: u32) {
        const TIMEOUT: std::time::Duration = std::time::Duration::from_millis(3000);
        const POLL_INTERVAL: std::time::Duration = std::time::Duration::from_millis(100);
        let deadline = std::time::Instant::now() + TIMEOUT;
        let mut last_seen = (0u32, 0u32);
        loop {
            if let Some((w, h)) = Self::query_ccd_source_size(device_name) {
                last_seen = (w, h);
                if last_seen == (width, height) {
                    println!("✅ {device_name} CCD source confirmed {width}×{height} — proceeding with DXGI rebind");
                    return;
                }
            }
            if std::time::Instant::now() >= deadline {
                println!(
                    "⚠️  {device_name} CCD source still {}×{} after {}ms (wanted {width}×{height}) — proceeding anyway",
                    last_seen.0, last_seen.1, TIMEOUT.as_millis()
                );
                return;
            }
            std::thread::sleep(POLL_INTERVAL);
        }
    }

    /// Returns the CCD `(width, height)` of the active source mode for
    /// `device_name`, or `None` if the display isn't in the active topology.
    ///
    /// Uses `QueryDisplayConfig(QDC_ONLY_ACTIVE_PATHS)` + a
    /// `DISPLAYCONFIG_DEVICE_INFO_GET_SOURCE_NAME` lookup to match by GDI
    /// name, then reads the `DISPLAYCONFIG_SOURCE_MODE` width/height from the
    /// mode array. Works for IddCx adapters (MttVDD) where
    /// `EnumDisplaySettingsW` always reports 0×0.
    fn query_ccd_source_size(device_name: &str) -> Option<(u32, u32)> {
        unsafe {
            let mut n_paths: u32 = 0;
            let mut n_modes: u32 = 0;
            if GetDisplayConfigBufferSizes(QDC_ONLY_ACTIVE_PATHS, &mut n_paths, &mut n_modes).0 != 0 {
                return None;
            }
            let mut paths = vec![DISPLAYCONFIG_PATH_INFO::default(); n_paths as usize];
            let mut modes = vec![DISPLAYCONFIG_MODE_INFO::default(); n_modes as usize];
            let mut out_paths = n_paths;
            let mut out_modes = n_modes;
            if QueryDisplayConfig(
                QDC_ONLY_ACTIVE_PATHS,
                &mut out_paths, paths.as_mut_ptr(),
                &mut out_modes, modes.as_mut_ptr(),
                None,
            ).0 != 0 {
                return None;
            }
            paths.truncate(out_paths as usize);
            modes.truncate(out_modes as usize);

            for i in 0..paths.len() {
                let mut src: DISPLAYCONFIG_SOURCE_DEVICE_NAME = std::mem::zeroed();
                src.header = DISPLAYCONFIG_DEVICE_INFO_HEADER {
                    r#type: DISPLAYCONFIG_DEVICE_INFO_GET_SOURCE_NAME,
                    size: std::mem::size_of::<DISPLAYCONFIG_SOURCE_DEVICE_NAME>() as u32,
                    adapterId: paths[i].sourceInfo.adapterId,
                    id: paths[i].sourceInfo.id,
                };
                if DisplayConfigGetDeviceInfo(&mut src.header as *mut _ as *mut _) != 0 {
                    continue;
                }
                let name = String::from_utf16_lossy(&src.viewGdiDeviceName);
                if !name.trim_end_matches('\0').eq_ignore_ascii_case(device_name) {
                    continue;
                }
                let adapter_id = paths[i].sourceInfo.adapterId;
                let source_id  = paths[i].sourceInfo.id;
                for j in 0..modes.len() {
                    if modes[j].infoType == DISPLAYCONFIG_MODE_INFO_TYPE_SOURCE
                        && modes[j].adapterId.HighPart == adapter_id.HighPart
                        && modes[j].adapterId.LowPart  == adapter_id.LowPart
                        && modes[j].id == source_id
                    {
                        let sm = &modes[j].Anonymous.sourceMode;
                        return Some((sm.width, sm.height));
                    }
                }
            }
            None
        }
    }

    /// Snaps `device_name`'s CCD source mode to `width`×`height`@`refresh_hz`
    /// using `QueryDisplayConfig(QDC_ONLY_ACTIVE_PATHS)` +
    /// `SetDisplayConfig(SDC_USE_SUPPLIED_DISPLAY_CONFIG)`.
    ///
    /// MttVDD is an IddCx virtual display driver — `ChangeDisplaySettingsExW`
    /// always returns `DISP_CHANGE_FAILED (-1)` on it because IddCx devices
    /// don't expose a legacy GDI mode slot. `EnumDisplaySettingsW` likewise
    /// returns 0×0 for the current settings. The CCD path (mirroring Apollo's
    /// `changeDisplaySettings2`) bypasses both limitations:
    ///
    ///   1. `QueryDisplayConfig(QDC_ONLY_ACTIVE_PATHS)` — get the live set of
    ///      active paths and their source/target mode arrays.
    ///   2. Find the path whose `viewGdiDeviceName` matches `device_name`.
    ///   3. Find the `DISPLAYCONFIG_SOURCE_MODE` entry for that path by
    ///      matching `adapterId` + `id` in the mode array.
    ///   4. Overwrite `sourceMode.width` / `sourceMode.height` and
    ///      `targetInfo.refreshRate = {refresh_hz × 1000, 1000}` (rational Hz).
    ///   5. `SetDisplayConfig(SDC_APPLY | SDC_USE_SUPPLIED_DISPLAY_CONFIG |
    ///      SDC_SAVE_TO_DATABASE | SDC_ALLOW_CHANGES)`.
    ///
    /// Best-effort: logs success or failure and never returns an error.
    /// Actual refresh rate (Hz) the OS reports for the active path driving
    /// `device_name` (`DISPLAYCONFIG_PATH_TARGET_INFO.refreshRate` after
    /// commit). `None` if the device has no active path or the query fails.
    fn query_ccd_target_refresh(device_name: &str) -> Option<f64> {
        let (paths, _modes) = Self::query_active_topology().ok()?;
        for path in &paths {
            if path.flags & DISPLAYCONFIG_PATH_ACTIVE == 0 {
                continue;
            }
            if !Self::path_is_device(path, device_name) {
                continue;
            }
            let num = path.targetInfo.refreshRate.Numerator as f64;
            let den = path.targetInfo.refreshRate.Denominator as f64;
            return (num > 0.0 && den > 0.0).then(|| num / den);
        }
        None
    }

    /// The display's current **SDR white level**, expressed in scRGB units
    /// (1.0 == 80 nits), for the active path driving `device_name`. `None` when
    /// the device has no active path or the query fails.
    ///
    /// This is the number Windows itself uses when compositing SDR content into
    /// an HDR (Advanced Color) surface — the "SDR content brightness" slider.
    /// Nova needs the identical value when it converts an SDR *capture* into an
    /// HDR session, otherwise the two disagree and the picture visibly changes
    /// brightness whenever the capture path switches: a UAC prompt swaps WGC
    /// (FP16, already composited by Windows at THIS level) for DDA (BGRA8,
    /// converted by our shader), and with a hardcoded constant the two land at
    /// different luminance (reported live 2026-08-11 as the screen brightening
    /// while the mouse moves during a UAC prompt and dimming when it stops —
    /// motion is what alternates real capture frames with the cached ones).
    ///
    /// `SDRWhiteLevel` is documented in units of 1/1000 of 80 nits, so
    /// `level / 1000.0` is directly the scRGB multiplier for SDR white; 1000
    /// (= 80 nits) is the Windows default when the slider has never moved.
    pub fn query_sdr_white_level(device_name: &str) -> Option<f32> {
        let (paths, _modes) = Self::query_active_topology().ok()?;
        for path in &paths {
            if path.flags & DISPLAYCONFIG_PATH_ACTIVE == 0 {
                continue;
            }
            if !Self::path_is_device(path, device_name) {
                continue;
            }
            let mut info = DISPLAYCONFIG_SDR_WHITE_LEVEL {
                header: DISPLAYCONFIG_DEVICE_INFO_HEADER {
                    r#type: DISPLAYCONFIG_DEVICE_INFO_GET_SDR_WHITE_LEVEL,
                    size: std::mem::size_of::<DISPLAYCONFIG_SDR_WHITE_LEVEL>() as u32,
                    adapterId: path.targetInfo.adapterId,
                    id: path.targetInfo.id,
                },
                ..Default::default()
            };
            let status = unsafe { DisplayConfigGetDeviceInfo(&mut info.header) };
            if status != 0 {
                println!("⚠️  SDR white level query for {device_name} failed (error {status})");
                return None;
            }
            if info.SDRWhiteLevel == 0 {
                return None;
            }
            return Some(info.SDRWhiteLevel as f32 / 1000.0);
        }
        None
    }

    /// Push the operator's `[hdr] sdr_white_nits` onto `device_name` — the same
    /// thing Settings' "SDR content brightness" slider does — but only while the
    /// display is in Advanced Color, because the level means nothing to an SDR
    /// output and "whenever HDR engages" is the contract. Returns a line for the
    /// log, or `None` when there was nothing to do (setting is 0, or no HDR).
    ///
    /// The call is `DisplayConfigSetDeviceInfo` with type `0xFFFFFFEE`
    /// (`DISPLAYCONFIG_DEVICE_INFO_SET_SDR_WHITE_LEVEL`) — undocumented and
    /// absent from `windows` 0.58, but it is what the Settings slider itself
    /// sends and it has been stable since 1709. The struct is the documented GET
    /// struct plus a `finalValue` byte (1 = commit, as opposed to a live preview
    /// while the slider is being dragged).
    ///
    /// Not trusted on its own word: the caller reads the level straight back
    /// with [`query_sdr_white_level`], and THAT value is what the shim's
    /// SDR→HDR conversion uses — so if Windows ignored the request the log says
    /// so and capture and conversion still agree with each other.
    pub fn apply_sdr_white_level(device_name: &str, nits: u16) -> Option<String> {
        if nits == 0 {
            return None;
        }
        let nits = nits.clamp(80, 480);
        let (adapter_id, target_id) = Self::find_target_for_device_name(device_name).ok()?;
        match Self::query_advanced_color_info(adapter_id, target_id) {
            Some((_, true)) => {}
            _ => return None, // SDR output: no SDR-in-HDR level to set
        }

        #[repr(C)]
        struct SetSdrWhiteLevel {
            header: DISPLAYCONFIG_DEVICE_INFO_HEADER,
            sdr_white_level: u32, // 1000 == 80 nits
            final_value: u8,
        }
        let level = u32::from(nits) * 1000 / 80;
        let req = SetSdrWhiteLevel {
            header: DISPLAYCONFIG_DEVICE_INFO_HEADER {
                r#type: DISPLAYCONFIG_DEVICE_INFO_TYPE(0xFFFF_FFEEu32 as i32),
                size: std::mem::size_of::<SetSdrWhiteLevel>() as u32,
                adapterId: adapter_id,
                id: target_id,
            },
            sdr_white_level: level,
            final_value: 1,
        };
        let ret = unsafe {
            DisplayConfigSetDeviceInfo(&req.header as *const DISPLAYCONFIG_DEVICE_INFO_HEADER)
        };
        Some(if ret == 0 {
            format!("🔆 SDR content brightness on {device_name} set to {nits} nits \
                (slider {}) from [hdr] sdr_white_nits", (nits - 80) / 4)
        } else {
            format!("⚠️  Setting SDR content brightness on {device_name} to {nits} nits \
                failed (error {ret}) — keeping Windows' own level")
        })
    }

    fn force_resolution(device_name: &str, width: u32, height: u32, refresh_hz: u32) {
        unsafe {
            let mut n_paths: u32 = 0;
            let mut n_modes: u32 = 0;
            let err = GetDisplayConfigBufferSizes(QDC_ONLY_ACTIVE_PATHS, &mut n_paths, &mut n_modes);
            if err.0 != 0 {
                println!("⚠️  force_resolution: GetDisplayConfigBufferSizes error {}", err.0);
                return;
            }

            let mut paths = vec![DISPLAYCONFIG_PATH_INFO::default(); n_paths as usize];
            let mut modes = vec![DISPLAYCONFIG_MODE_INFO::default(); n_modes as usize];
            let mut out_paths = n_paths;
            let mut out_modes  = n_modes;
            let err = QueryDisplayConfig(
                QDC_ONLY_ACTIVE_PATHS,
                &mut out_paths, paths.as_mut_ptr(),
                &mut out_modes, modes.as_mut_ptr(),
                None,
            );
            if err.0 != 0 {
                println!("⚠️  force_resolution: QueryDisplayConfig error {}", err.0);
                return;
            }
            paths.truncate(out_paths as usize);
            modes.truncate(out_modes as usize);

            // Walk active paths looking for the one whose GDI name is device_name.
            'outer: for i in 0..paths.len() {
                let mut src: DISPLAYCONFIG_SOURCE_DEVICE_NAME = std::mem::zeroed();
                src.header = DISPLAYCONFIG_DEVICE_INFO_HEADER {
                    r#type: DISPLAYCONFIG_DEVICE_INFO_GET_SOURCE_NAME,
                    size: std::mem::size_of::<DISPLAYCONFIG_SOURCE_DEVICE_NAME>() as u32,
                    adapterId: paths[i].sourceInfo.adapterId,
                    id:        paths[i].sourceInfo.id,
                };
                if DisplayConfigGetDeviceInfo(&mut src.header as *mut _ as *mut _) != 0 {
                    continue;
                }
                let name = String::from_utf16_lossy(&src.viewGdiDeviceName);
                if !name.trim_end_matches('\0').eq_ignore_ascii_case(device_name) {
                    continue;
                }

                // Found the right path — locate its source-mode entry by (adapterId, id).
                let adapter_id = paths[i].sourceInfo.adapterId;
                let source_id  = paths[i].sourceInfo.id;
                for j in 0..modes.len() {
                    if modes[j].infoType != DISPLAYCONFIG_MODE_INFO_TYPE_SOURCE {
                        continue;
                    }
                    if modes[j].adapterId.HighPart != adapter_id.HighPart
                        || modes[j].adapterId.LowPart != adapter_id.LowPart
                        || modes[j].id != source_id
                    {
                        continue;
                    }

                    let cur_w = modes[j].Anonymous.sourceMode.width;
                    let cur_h = modes[j].Anonymous.sourceMode.height;
                    println!(
                        "🔧 CCD: {device_name} source {cur_w}×{cur_h} → {width}×{height}@{refresh_hz}Hz"
                    );
                    modes[j].Anonymous.sourceMode.width  = width;
                    modes[j].Anonymous.sourceMode.height = height;

                    // Apollo pattern: {refresh_rate_mHz, 1000} — mHz = Hz × 1000
                    paths[i].targetInfo.refreshRate.Numerator   = refresh_hz * 1000;
                    paths[i].targetInfo.refreshRate.Denominator = 1000;
                    // CRITICAL: invalidate the path's target-mode index. The
                    // existing target-mode entry still carries the OLD
                    // videoSignalInfo (e.g. a 60 Hz vSyncFreq); with
                    // SDC_ALLOW_CHANGES Windows resolves the conflict in favor
                    // of the explicit target mode and SILENTLY keeps 60 Hz
                    // while returning success (observed live 2026-07-06: VDD
                    // stuck at 4K@60 for a 4K@120 session → client capped at
                    // 60 fps). With the index invalid, SetDisplayConfig
                    // derives a fresh target mode honoring
                    // targetInfo.refreshRate — the same pattern Sunshine's
                    // libdisplaydevice uses to change refresh rate.
                    // (0xffffffff = DISPLAYCONFIG_PATH_MODE_IDX_INVALID)
                    paths[i].targetInfo.Anonymous.modeInfoIdx = 0xffff_ffff;

                    let status = SetDisplayConfig(
                        Some(&paths),
                        Some(&modes),
                        SDC_APPLY | SDC_USE_SUPPLIED_DISPLAY_CONFIG | SDC_SAVE_TO_DATABASE | SDC_ALLOW_CHANGES,
                    );
                    if status == 0 {
                        // Don't trust the success code for the refresh rate —
                        // read back what the OS actually committed.
                        match Self::query_ccd_target_refresh(device_name) {
                            Some(actual) if (actual - refresh_hz as f64).abs() < 1.5 => {
                                println!("✅ {device_name} CCD mode set to {width}×{height}@{refresh_hz}Hz (committed {actual:.0}Hz)");
                            }
                            Some(actual) => {
                                println!("⚠️  {device_name} CCD size set to {width}×{height} but refresh committed at {actual:.0}Hz (requested {refresh_hz}Hz) — check vdd_settings.xml mode table");
                            }
                            None => {
                                println!("✅ {device_name} CCD mode set to {width}×{height}@{refresh_hz}Hz (refresh read-back unavailable)");
                            }
                        }
                    } else {
                        println!("⚠️  force_resolution: SetDisplayConfig error {status}");
                    }
                    break 'outer;
                }
                // Path found but no matching source-mode entry in the array.
                println!("⚠️  force_resolution: source mode for {device_name} not found in CCD mode array");
                break;
            }
        }
    }

    fn wait_for_virtual_display_device_name() -> Option<String> {
        for attempt in 0..10 {
            if let Some(name) = Self::find_virtual_display_device_name() {
                return Some(name);
            }
            if attempt < 9 {
                std::thread::sleep(std::time::Duration::from_millis(200));
            }
        }
        None
    }

    /// Finds the GDI device name (`\\.\DISPLAYn`) of the enabled virtual
    /// monitor by enumerating adapter-level `EnumDisplayDevicesW(None, i,
    /// ...)` entries and matching `DeviceID` against [`VDD_HARDWARE_ID`]
    /// (case-insensitive) — the same hardware-id substring match
    /// [`open_devnode`] uses, just via GDI's enumeration instead of SetupAPI.
    fn find_virtual_display_device_name() -> Option<String> {
        unsafe {
            let mut index = 0u32;
            loop {
                let mut device = DISPLAY_DEVICEW {
                    cb: std::mem::size_of::<DISPLAY_DEVICEW>() as u32,
                    ..Default::default()
                };
                if !EnumDisplayDevicesW(PCWSTR::null(), index, &mut device, 0).as_bool() {
                    return None;
                }

                let device_id = String::from_utf16_lossy(&device.DeviceID);
                if device_id.to_uppercase().contains("MTTVDD") {
                    return Some(String::from_utf16_lossy(&device.DeviceName).trim_end_matches('\0').to_string());
                }

                index += 1;
            }
        }
    }

    /// Finds the GDI device name of the VDD monitor **that is currently
    /// attached to the desktop** (i.e. `DISPLAY_DEVICE_ATTACHED_TO_DESKTOP`
    /// is set in its `StateFlags`).
    ///
    /// Called after `SDC_TOPOLOGY_EXTEND` to capture the post-EXTEND name.
    /// The VDD's GDI index can change between the boot-time enable and the
    /// on-demand enable (e.g. `\\.\DISPLAY15` → `\\.\DISPLAY17`) because
    /// Windows re-assigns display numbers based on adapter enumeration order.
    /// Waiting until `ATTACHED_TO_DESKTOP` is set gives both a reliable
    /// "DWM has committed the topology" signal and the correct current name.
    ///
    /// `DISPLAY_DEVICE_ATTACHED_TO_DESKTOP = 0x0000_0001` (wingdi.h).
    fn find_vdd_attached_to_desktop() -> Option<String> {
        const ATTACHED: u32 = 0x0000_0001;
        unsafe {
            let mut index = 0u32;
            loop {
                let mut device = DISPLAY_DEVICEW {
                    cb: std::mem::size_of::<DISPLAY_DEVICEW>() as u32,
                    ..Default::default()
                };
                if !EnumDisplayDevicesW(PCWSTR::null(), index, &mut device, 0).as_bool() {
                    return None;
                }
                let device_id = String::from_utf16_lossy(&device.DeviceID);
                if device_id.to_uppercase().contains("MTTVDD")
                    && device.StateFlags & ATTACHED != 0
                {
                    return Some(
                        String::from_utf16_lossy(&device.DeviceName)
                            .trim_end_matches('\0')
                            .to_string(),
                    );
                }
                index += 1;
            }
        }
    }

    // -------------------------------------------------------------
    // CCD / GDI helpers (primary display switching)
    // -------------------------------------------------------------

    /// Records the current primary display's GDI device name, resolution,
    /// refresh rate, and position. Used only by the `#[ignore]`d CCD/GDI
    /// diagnostics below — [`activate_for_stream`]/[`deactivate_after_stream`]
    /// save/restore the full CCD topology instead (see `saved_topology`,
    /// [`Self::query_all_topology`], [`Self::restore_topology`]).
    #[cfg(test)]
    fn snapshot_current_primary() -> Result<DisplaySnapshot, String> {
        unsafe {
            let mut index = 0u32;
            loop {
                let mut device = DISPLAY_DEVICEW {
                    cb: std::mem::size_of::<DISPLAY_DEVICEW>() as u32,
                    ..Default::default()
                };
                if !EnumDisplayDevicesW(PCWSTR::null(), index, &mut device, 0).as_bool() {
                    return Err("EnumDisplayDevicesW found no display with DISPLAY_DEVICE_PRIMARY_DEVICE set".to_string());
                }

                if device.StateFlags & DISPLAY_DEVICE_PRIMARY_DEVICE != 0 {
                    let device_name = String::from_utf16_lossy(&device.DeviceName).trim_end_matches('\0').to_string();

                    let name_w: Vec<u16> = device_name.encode_utf16().chain(std::iter::once(0)).collect();
                    let mut mode = DEVMODEW {
                        dmSize: std::mem::size_of::<DEVMODEW>() as u16,
                        ..Default::default()
                    };
                    if !EnumDisplaySettingsW(PCWSTR(name_w.as_ptr()), ENUM_CURRENT_SETTINGS, &mut mode).as_bool() {
                        return Err(format!("EnumDisplaySettingsW(ENUM_CURRENT_SETTINGS) failed for {device_name}"));
                    }

                    let position = mode.Anonymous1.Anonymous2.dmPosition;

                    return Ok(DisplaySnapshot {
                        device_name,
                        width: mode.dmPelsWidth,
                        height: mode.dmPelsHeight,
                        refresh_hz: mode.dmDisplayFrequency,
                        position: (position.x, position.y),
                    });
                }

                index += 1;
            }
        }
    }

    /// Shared `GetDisplayConfigBufferSizes`/`QueryDisplayConfig` loop backing
    /// [`query_active_topology`] (`QDC_ONLY_ACTIVE_PATHS`),
    /// [`query_all_topology`] (`QDC_ALL_PATHS`), and
    /// [`query_database_topology`] (`QDC_DATABASE_CURRENT`).
    ///
    /// Loops on `ERROR_INSUFFICIENT_BUFFER` since the topology can change
    /// between [`GetDisplayConfigBufferSizes`] and [`QueryDisplayConfig`]
    /// (e.g. a monitor is plugged/unplugged concurrently).
    ///
    /// `QueryDisplayConfig`'s `currentTopologyId` out-param is documented as
    /// **required (non-null) when `flags == QDC_DATABASE_CURRENT`, and
    /// required to be null for every other flag** — passing the wrong one
    /// either way is `ERROR_INVALID_PARAMETER`/87. [`query_database_topology`]
    /// hitting exactly this (always passing `None`) was the cause of App 5's
    /// pre-activation Error 87, even though `GetDisplayConfigBufferSizes` and
    /// `QueryDisplayConfig` were already called with the same `flags`.
    fn query_topology(flags: QUERY_DISPLAY_CONFIG_FLAGS) -> Result<(Vec<DISPLAYCONFIG_PATH_INFO>, Vec<DISPLAYCONFIG_MODE_INFO>), String> {
        unsafe {
            loop {
                let mut num_paths = 0u32;
                let mut num_modes = 0u32;
                let err = GetDisplayConfigBufferSizes(flags, &mut num_paths, &mut num_modes);
                if err.0 != 0 {
                    return Err(format!("GetDisplayConfigBufferSizes failed (error {})", err.0));
                }

                let mut paths = vec![DISPLAYCONFIG_PATH_INFO::default(); num_paths as usize];
                let mut modes = vec![DISPLAYCONFIG_MODE_INFO::default(); num_modes as usize];
                let mut out_paths = num_paths;
                let mut out_modes = num_modes;

                let mut topology_id = DISPLAYCONFIG_TOPOLOGY_ID::default();
                let topology_id_ptr: Option<*mut DISPLAYCONFIG_TOPOLOGY_ID> = if flags == QDC_DATABASE_CURRENT {
                    Some(&mut topology_id as *mut DISPLAYCONFIG_TOPOLOGY_ID)
                } else {
                    None
                };

                let err = QueryDisplayConfig(
                    flags,
                    &mut out_paths,
                    paths.as_mut_ptr(),
                    &mut out_modes,
                    modes.as_mut_ptr(),
                    topology_id_ptr,
                );
                if err == ERROR_INSUFFICIENT_BUFFER {
                    continue;
                }
                if err.0 != 0 {
                    return Err(format!("QueryDisplayConfig failed (error {})", err.0));
                }

                paths.truncate(out_paths as usize);
                modes.truncate(out_modes as usize);
                return Ok((paths, modes));
            }
        }
    }

    /// Queries the active CCD display topology: one [`DISPLAYCONFIG_PATH_INFO`]
    /// per active path plus the backing source/target mode info array.
    #[allow(dead_code)]
    fn query_active_topology() -> Result<(Vec<DISPLAYCONFIG_PATH_INFO>, Vec<DISPLAYCONFIG_MODE_INFO>), String> {
        Self::query_topology(QDC_ONLY_ACTIVE_PATHS)
    }

    /// Queries the full CCD display topology, including paths that are
    /// currently inactive (e.g. a physical monitor about to be detached, or
    /// the virtual display's path before it's activated). Used by
    /// [`deactivate_other_paths`], which needs the about-to-be-deactivated
    /// physical path(s) present in the array (with `DISPLAYCONFIG_PATH_ACTIVE`
    /// cleared) — `SDC_USE_SUPPLIED_DISPLAY_CONFIG` with an all-paths array is
    /// the documented way to flip individual paths active/inactive without
    /// disturbing the rest of the topology.
    ///
    /// Used by [`deactivate_other_paths`] to toggle individual paths
    /// active/inactive in place, and by [`restore_topology`] (a fresh call,
    /// not [`VirtualDisplay::saved_topology`] itself) as the apply payload
    /// when reverting that toggle.
    fn query_all_topology() -> Result<(Vec<DISPLAYCONFIG_PATH_INFO>, Vec<DISPLAYCONFIG_MODE_INFO>), String> {
        Self::query_topology(QDC_ALL_PATHS)
    }

    /// Queries the CCD database's current topology — every path/mode the
    /// database knows about (active or not), including inactive paths (e.g.
    /// the dormant virtual display before activation).
    ///
    /// Used by [`activate_for_stream`] for `self.saved_topology`, which
    /// [`restore_topology`] consults as a "what was active and where"
    /// reference. NOT a valid `SetDisplayConfig
    /// (SDC_USE_SUPPLIED_DISPLAY_CONFIG | SDC_APPLY)` payload — that
    /// combination returns `ERROR_INVALID_PARAMETER`/87 for
    /// `QDC_DATABASE_CURRENT`-sourced arrays (see [`restore_topology`]).
    fn query_database_topology() -> Result<(Vec<DISPLAYCONFIG_PATH_INFO>, Vec<DISPLAYCONFIG_MODE_INFO>), String> {
        Self::query_topology(QDC_DATABASE_CURRENT)
    }

    /// Resolves a CCD path source (`adapterId`/`id`) to its GDI device name
    /// (e.g. `\\.\DISPLAY3`) via
    /// `DisplayConfigGetDeviceInfo(DISPLAYCONFIG_DEVICE_INFO_GET_SOURCE_NAME)`.
    fn gdi_device_name_for_source(adapter_id: LUID, source_id: u32) -> Option<String> {
        let mut request = DISPLAYCONFIG_SOURCE_DEVICE_NAME {
            header: DISPLAYCONFIG_DEVICE_INFO_HEADER {
                r#type: DISPLAYCONFIG_DEVICE_INFO_GET_SOURCE_NAME,
                size: std::mem::size_of::<DISPLAYCONFIG_SOURCE_DEVICE_NAME>() as u32,
                adapterId: adapter_id,
                id: source_id,
            },
            ..Default::default()
        };
        let status = unsafe { DisplayConfigGetDeviceInfo(&mut request.header) };
        if status != 0 {
            return None;
        }
        Some(String::from_utf16_lossy(&request.viewGdiDeviceName).trim_end_matches('\0').to_string())
    }

    #[allow(dead_code)]
    /// Makes the display identified by GDI device name `device_name` the new
    /// desktop primary, using the modern CCD topology API
    /// (`QueryDisplayConfig`/`SetDisplayConfig`) rather than the legacy
    /// `ChangeDisplaySettingsExW`/`CDS_SET_PRIMARY` path — the latter returns
    /// `DISP_CHANGE_FAILED` outright on this driver stack, even as a true
    /// no-op (see `set_primary_noop_diagnostic`).
    ///
    /// GDI's notion of "primary" is the display source sitting at desktop
    /// origin `(0, 0)`. So this:
    ///   1. Queries the active topology (`QDC_ONLY_ACTIVE_PATHS`).
    ///   2. Finds the source-mode entry for `device_name` (via
    ///      [`gdi_device_name_for_source`]) and the source-mode entry
    ///      currently positioned at `(0, 0)` (the display being demoted).
    ///   3. Swaps positions: `device_name`'s source mode moves to `(0, 0)`;
    ///      the demoted source moves to `(device_name's width, 0)` so it
    ///      doesn't overlap.
    ///   4. Re-applies the (otherwise unchanged) path/mode arrays via
    ///      `SetDisplayConfig(SDC_APPLY | SDC_USE_SUPPLIED_DISPLAY_CONFIG |
    ///      SDC_SAVE_TO_DATABASE | SDC_ALLOW_CHANGES)`.
    ///
    /// This only repositions sources within the existing active-path set —
    /// it never marks a path active/inactive, so it can't blank a physical
    /// monitor outright (the safer of the two approaches discussed for
    /// keeping the host monitor dark: `app_launcher::sleep_displays()`
    /// already handles "dark" via `SC_MONITORPOWER` independently of which
    /// display is primary).
    ///
    /// No-ops (logs and returns `Ok`) if `device_name` is already at `(0,
    /// 0)`.
    fn set_primary_display(device_name: &str) -> Result<(), String> {
        let (paths, mut modes) = Self::query_active_topology()?;

        let mut target_idx: Option<usize> = None;
        let mut origin_idx: Option<usize> = None;

        for path in &paths {
            let idx = unsafe { path.sourceInfo.Anonymous.modeInfoIdx } as usize;
            if idx >= modes.len() || modes[idx].infoType != DISPLAYCONFIG_MODE_INFO_TYPE_SOURCE {
                continue;
            }

            let Some(name) = Self::gdi_device_name_for_source(path.sourceInfo.adapterId, path.sourceInfo.id) else {
                continue;
            };
            if name.eq_ignore_ascii_case(device_name) {
                target_idx = Some(idx);
            }

            let pos = unsafe { modes[idx].Anonymous.sourceMode.position };
            if pos.x == 0 && pos.y == 0 {
                origin_idx = Some(idx);
            }
        }

        let target_idx = target_idx.ok_or_else(|| format!("{device_name} not found among active CCD display paths"))?;

        if origin_idx == Some(target_idx) {
            println!("🖥️  {device_name} is already the desktop primary (CCD source at (0,0))");
            return Ok(());
        }

        let target_width = unsafe { modes[target_idx].Anonymous.sourceMode.width } as i32;

        if let Some(origin_idx) = origin_idx {
            modes[origin_idx].Anonymous.sourceMode.position = POINTL { x: target_width, y: 0 };
        }
        modes[target_idx].Anonymous.sourceMode.position = POINTL { x: 0, y: 0 };

        let flags = SDC_APPLY | SDC_USE_SUPPLIED_DISPLAY_CONFIG | SDC_SAVE_TO_DATABASE | SDC_ALLOW_CHANGES;
        let status = unsafe { SetDisplayConfig(Some(&paths), Some(&modes), flags) };
        if status != 0 {
            return Err(format!("SetDisplayConfig failed to make {device_name} the CCD primary (error {status})"));
        }

        Ok(())
    }

    #[allow(dead_code)]
    /// "True headless": clears `DISPLAYCONFIG_PATH_ACTIVE` on every currently
    /// active CCD path except the one whose source resolves to
    /// `virtual_device`, then commits via `SetDisplayConfig`.
    ///
    /// Re-queries [`query_all_topology`] (not just the active subset) so the
    /// physical path(s) being deactivated stay present in the supplied array
    /// — `SetDisplayConfig(SDC_USE_SUPPLIED_DISPLAY_CONFIG)` with an all-paths
    /// array is the documented mechanism for toggling individual paths
    /// active/inactive in place, leaving the rest of the topology (source
    /// positions, modes, etc.) untouched. After this call, `virtual_device`
    /// is the only active display — equivalent to physically unplugging every
    /// other monitor, without touching `Root\MttVDD`'s devnode-enabled state.
    ///
    /// Returns `Err` if `virtual_device` isn't found among the currently
    /// active paths (it should always be, since [`activate_for_stream`] calls
    /// [`set_primary_display`]`(virtual_device)` first) or if
    /// `SetDisplayConfig` rejects the change.
    fn deactivate_other_paths(virtual_device: &str) -> Result<(), String> {
        let (mut paths, modes) = Self::query_all_topology()?;

        let mut found_virtual = false;
        for path in &mut paths {
            if path.flags & DISPLAYCONFIG_PATH_ACTIVE == 0 {
                continue;
            }

            let idx = unsafe { path.sourceInfo.Anonymous.modeInfoIdx } as usize;
            let is_virtual = idx < modes.len()
                && modes[idx].infoType == DISPLAYCONFIG_MODE_INFO_TYPE_SOURCE
                && Self::gdi_device_name_for_source(path.sourceInfo.adapterId, path.sourceInfo.id)
                    .is_some_and(|name| name.eq_ignore_ascii_case(virtual_device));

            if is_virtual {
                found_virtual = true;
            } else {
                path.flags &= !DISPLAYCONFIG_PATH_ACTIVE;
            }
        }

        if !found_virtual {
            return Err(format!("{virtual_device} not found among active CCD display paths"));
        }

        let flags = SDC_APPLY | SDC_USE_SUPPLIED_DISPLAY_CONFIG | SDC_SAVE_TO_DATABASE | SDC_ALLOW_CHANGES;
        let status = unsafe { SetDisplayConfig(Some(&paths), Some(&modes), flags) };
        if status != 0 {
            return Err(format!("SetDisplayConfig failed to deactivate other display paths (error {status})"));
        }

        Ok(())
    }

    /// Atomically promotes `device_name` to the desktop primary **and** clears
    /// `DISPLAYCONFIG_PATH_ACTIVE` on every other path in a single
    /// `SetDisplayConfig` call.
    ///
    /// The two-step sequence (`set_primary_display` then `deactivate_other_paths`)
    /// created a race window where the VDD held position (0,0) while physical
    /// monitors were still active — UAC prompts and window-manager focus events
    /// landed on the headless canvas during that gap. Collapsing both mutations
    /// into one transaction eliminates that window.
    ///
    /// Uses `QDC_ALL_PATHS` so inactive paths remain present in the applied
    /// array (required by `SDC_USE_SUPPLIED_DISPLAY_CONFIG`). Mode indices are
    /// valid for currently-active paths; inactive paths are left untouched.
    fn set_primary_and_deactivate_others(device_name: &str) -> Result<(), String> {
        let (mut paths, mut modes) = Self::query_all_topology()?;

        let mut found_virtual = false;

        for path in &mut paths {
            if path.flags & DISPLAYCONFIG_PATH_ACTIVE == 0 {
                continue;
            }

            let idx = unsafe { path.sourceInfo.Anonymous.modeInfoIdx } as usize;
            if idx >= modes.len() || modes[idx].infoType != DISPLAYCONFIG_MODE_INFO_TYPE_SOURCE {
                continue;
            }

            let is_virtual = Self::gdi_device_name_for_source(
                path.sourceInfo.adapterId,
                path.sourceInfo.id,
            )
            .is_some_and(|n| n.eq_ignore_ascii_case(device_name));

            if is_virtual {
                // Place VDD at the desktop origin — GDI's definition of "primary".
                modes[idx].Anonymous.sourceMode.position = POINTL { x: 0, y: 0 };
                found_virtual = true;
            } else {
                // Deactivate every other active path in the same call.
                path.flags &= !DISPLAYCONFIG_PATH_ACTIVE;
            }
        }

        if !found_virtual {
            return Err(format!("{device_name} not found among active CCD paths — cannot promote to primary"));
        }

        let flags = SDC_APPLY | SDC_USE_SUPPLIED_DISPLAY_CONFIG | SDC_SAVE_TO_DATABASE | SDC_ALLOW_CHANGES;
        let status = unsafe { SetDisplayConfig(Some(&paths), Some(&modes), flags) };
        if status != 0 {
            return Err(format!(
                "SetDisplayConfig failed to atomically set {device_name} as primary and deactivate other paths (error {status})"
            ));
        }

        Ok(())
    }

    /// Reverses [`deactivate_other_paths`]/[`set_primary_display`] by cloning
    /// `saved` itself — the [`query_database_topology`] snapshot
    /// [`activate_for_stream`] captures into `self.saved_topology` before it
    /// touches anything — instead of starting from a fresh
    /// [`query_all_topology`].
    ///
    /// `QDC_ALL_PATHS` returns one path entry per (source × every target the
    /// adapter could possibly drive that source to). On this system the
    /// physical source (`\\.\DISPLAY1`, one `(adapterId, sourceId)` pair)
    /// alone appears in 7 of its 29 entries — all resolving to the same GDI
    /// name via [`gdi_device_name_for_source`], which depends only on
    /// `sourceInfo.adapterId`/`id`, not `targetInfo`. The old approach
    /// matched `saved`'s single `\\.\DISPLAY1` entry against a fresh
    /// `QDC_ALL_PATHS` snapshot by GDI name, matched all 7 of those, and
    /// setting `DISPLAYCONFIG_PATH_ACTIVE` on all 7 asked `SetDisplayConfig`
    /// for one source driving 7 simultaneously-active targets —
    /// `ERROR_INVALID_PARAMETER`/87.
    ///
    /// `saved.0`/`saved.1` don't have this ambiguity: `QDC_DATABASE_CURRENT`
    /// returns one entry per *actually configured* path — on this system
    /// exactly two, `\\.\DISPLAY1` and `virtual_device`, both active (the
    /// extended-desktop state [`activate_for_stream`] started from) — each
    /// already pointing at its own valid
    /// `DISPLAYCONFIG_MODE_INFO_TYPE_SOURCE`/`_TARGET` entries in `saved.1`.
    /// Cloning both vectors and:
    ///
    ///   1. clearing `DISPLAYCONFIG_PATH_ACTIVE` on the path whose source
    ///      resolves (via [`gdi_device_name_for_source`]) to `virtual_device`
    ///      — leaving its mode-info entries exactly as cloned, the same
    ///      "clear ACTIVE, leave modeInfoIdx pointing at still-valid
    ///      entries" pattern [`deactivate_other_paths`] uses (proven to
    ///      round-trip), and
    ///   2. zeroing each remaining active path's source-mode `position` to
    ///      `(0, 0)` — undoing [`set_primary_display`]'s swap so the lone
    ///      remaining display sits at the desktop origin/primary even if
    ///      `saved` itself reflects a topology where `virtual_device` was
    ///      primary,
    ///
    /// yields a minimal, internally-consistent array for
    /// `SetDisplayConfig(SDC_APPLY | SDC_USE_SUPPLIED_DISPLAY_CONFIG |
    /// SDC_SAVE_TO_DATABASE | SDC_ALLOW_CHANGES)` — same flags as
    /// [`deactivate_other_paths`].
    fn restore_topology(
        saved: &(Vec<DISPLAYCONFIG_PATH_INFO>, Vec<DISPLAYCONFIG_MODE_INFO>),
        virtual_device: Option<&str>,
    ) -> Result<(), String> {
        let mut paths = saved.0.clone();
        let mut modes = saved.1.clone();

        for path in &mut paths {
            if path.flags & DISPLAYCONFIG_PATH_ACTIVE == 0 {
                continue;
            }

            let is_virtual = virtual_device.is_some_and(|vd| {
                Self::gdi_device_name_for_source(path.sourceInfo.adapterId, path.sourceInfo.id)
                    .is_some_and(|name| name.eq_ignore_ascii_case(vd))
            });

            if is_virtual {
                path.flags &= !DISPLAYCONFIG_PATH_ACTIVE;
                continue;
            }

            let idx = unsafe { path.sourceInfo.Anonymous.modeInfoIdx } as usize;
            if idx < modes.len() && modes[idx].infoType == DISPLAYCONFIG_MODE_INFO_TYPE_SOURCE {
                modes[idx].Anonymous.sourceMode.position = POINTL { x: 0, y: 0 };
            }
        }

        // Guard: if clearing what we believe is the virtual device's path
        // leaves ZERO active paths, `is_virtual`'s LIVE gdi_device_name_for_source
        // lookup has misattributed a path that was genuinely the PHYSICAL
        // monitor at snapshot time. This happens when `saved` was captured
        // before the VDD's devnode was ever enabled (the common case — the
        // VDD sits hardware-disabled between streams) and Windows later
        // reassigns that exact (adapterId, sourceId) slot to the VDD once its
        // devnode enables/extends; the stale coordinates then "look like" the
        // VDD under a fresh lookup even though they were never it. Submitting
        // a zero-active-path config always fails with error 87 — confirmed
        // live (2026-07-20, `/cancel` right after a session's first-ever
        // activation). Recover exactly like the already-hardened
        // `ccd_isolate_vdd_and_restore_primary`/`ccd_deactivate_vdd_path`:
        // re-light physical via `SDC_TOPOLOGY_EXTEND` on the CURRENT topology
        // (not the stale saved one), then deactivate whatever CURRENTLY
        // resolves to `virtual_device` — sidesteps the stale-coordinate
        // misattribution entirely since that re-resolves fresh.
        if !paths.iter().any(|p| p.flags & DISPLAYCONFIG_PATH_ACTIVE != 0) {
            println!("🔎 restore_topology: saved snapshot's only active path now resolves to the \
                virtual device (stale adapter/source coordinates) — re-lighting physical directly");
            return match virtual_device {
                Some(vd) => {
                    let vd = Self::extend_topology_and_wait_for_physical(vd)?;
                    Self::ccd_deactivate_vdd_path(&vd).map(|_| ())
                }
                None => Self::extend_topology_and_wait_for_physical("").map(|_| ()),
            };
        }

        let flags = SDC_APPLY | SDC_USE_SUPPLIED_DISPLAY_CONFIG | SDC_SAVE_TO_DATABASE | SDC_ALLOW_CHANGES;
        let status = unsafe { SetDisplayConfig(Some(&paths), Some(&modes), flags) };
        if status != 0 {
            println!("🔎 restore_topology failed (error {status}) — dumping path state:");
            for (i, p) in paths.iter().enumerate() {
                let name = Self::gdi_device_name_for_source(p.sourceInfo.adapterId, p.sourceInfo.id);
                let (src_idx, tgt_idx) = unsafe { (p.sourceInfo.Anonymous.modeInfoIdx, p.targetInfo.Anonymous.modeInfoIdx) };
                let src_valid = (src_idx as usize) < modes.len() && modes[src_idx as usize].infoType == DISPLAYCONFIG_MODE_INFO_TYPE_SOURCE;
                let pos = src_valid.then(|| unsafe { modes[src_idx as usize].Anonymous.sourceMode.position });
                println!(
                    "🔎   path[{i}]: gdi={name:?} adapterId={:#x}:{:#x} sourceId={} active={} src_idx={src_idx} tgt_idx={tgt_idx} pos={pos:?} (modes.len()={})",
                    p.sourceInfo.adapterId.HighPart, p.sourceInfo.adapterId.LowPart, p.sourceInfo.id,
                    p.flags & DISPLAYCONFIG_PATH_ACTIVE != 0, modes.len()
                );
            }

            // Error 87 (ERROR_INVALID_PARAMETER) means the saved snapshot is stale —
            // the display pipeline changed mid-session (e.g. HDR toggle, devnode
            // cycle, or display driver reset) and mode indices no longer match.
            // Fall back to SDC_FORCE_MODE_ENUMERATION: Windows re-interrogates every
            // connected GPU output from scratch and rebuilds the topology to match
            // whatever is physically present, restoring the physical primary without
            // needing valid saved path/mode data.
            if status == 87 {
                println!("🔄 Error 87 — saved topology stale; forcing SDC_FORCE_MODE_ENUMERATION reset");
                let fallback_status = unsafe {
                    SetDisplayConfig(
                        None::<&[DISPLAYCONFIG_PATH_INFO]>,
                        None::<&[DISPLAYCONFIG_MODE_INFO]>,
                        SDC_APPLY | SDC_FORCE_MODE_ENUMERATION,
                    )
                };
                if fallback_status == 0 {
                    println!("✅ SDC_FORCE_MODE_ENUMERATION succeeded — displays reset to PnP defaults");
                    return Ok(());
                }
                println!("⚠️  SDC_FORCE_MODE_ENUMERATION also failed (error {fallback_status}) — display may need manual reset");
            }

            return Err(format!("SetDisplayConfig failed to restore the saved display topology (error {status})"));
        }

        Ok(())
    }

}

impl Default for VirtualDisplay {
    fn default() -> Self {
        Self::new()
    }
}

impl Drop for VirtualDisplay {
    fn drop(&mut self) {
        if self.active {
            println!("🛡️  VirtualDisplay drop — restoring physical display topology before exit");
            if let Err(e) = self.deactivate_after_stream() {
                println!("⚠️  VirtualDisplay drop cleanup failed: {e}");
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The hot-resume path must refuse in every state where re-using the
    /// display would be a guess.
    ///
    /// These are the guards that run BEFORE any CCD query, plus the read-back
    /// itself — which is exercised here for real, because a device name that
    /// does not exist can never appear in the live topology, so "unknown ⇒
    /// mismatch" is checked against the actual Windows call rather than a mock.
    ///
    /// The consequence of getting these wrong is not a failed resume (harmless
    /// — the caller falls through to full activation) but a session streaming a
    /// display that is not the shape it promised the client.
    #[test]
    fn a_hot_resume_refuses_anything_it_cannot_verify() {
        // Nothing is up at all.
        let mut vd = VirtualDisplay::new();
        assert!(matches!(vd.resume_suspended(1920, 1080, 60), Resume::Mismatch(_)));

        // Active, but streaming — someone else is using it.
        vd.active = true;
        vd.active_device_name = Some("\\\\.\\DISPLAY_NOPE".to_string());
        vd.suspended_since = None;
        match vd.resume_suspended(1920, 1080, 60) {
            Resume::Mismatch(why) => assert!(why.contains("in use"), "{why}"),
            Resume::Reused => panic!("must not reclaim a display that is still streaming"),
        }

        // Detached, but the display is not in the live topology, so its
        // committed mode is unknowable. Must NOT be assumed from
        // `active_resolution`, which is only what we last asked for.
        vd.suspended_since = Some(Instant::now());
        vd.active_resolution = Some((1920, 1080));
        match vd.resume_suspended(1920, 1080, 60) {
            Resume::Mismatch(why) => assert!(
                why.contains("not in the active topology"),
                "expected the read-back to refuse, got: {why}"
            ),
            Resume::Reused => panic!("must not trust active_resolution over the committed mode"),
        }

        // A refusal must leave the display state untouched: the caller is about
        // to run the full activation and a half-cleared suspension would make
        // the grace clock's local view disagree with the Master's.
        assert!(vd.suspended_since.is_some(), "a refusal must not clear the suspension");
        assert!(vd.active, "a refusal must not deactivate anything");
    }

    /// The baseline outlives the process that captured it (a Worker respawn is
    /// routine under the split), so the on-disk form has to survive a
    /// round-trip exactly — a mangled refresh rate would be re-asserted onto
    /// the operator's monitor.
    #[test]
    fn physical_baseline_survives_the_disk_round_trip() {
        let modes = vec![
            PhysicalMode { device: "\\\\.\\DISPLAY1".into(), width: 2560, height: 1440, refresh_hz: 60 },
            PhysicalMode { device: "\\\\.\\DISPLAY2".into(), width: 3840, height: 2160, refresh_hz: 120 },
        ];
        assert_eq!(parse_baseline(&serialize_baseline(&modes)), modes);
    }

    /// A corrupt or hand-edited baseline must degrade to "no baseline", never
    /// to a bogus mode: the worst acceptable outcome is the pre-fix behaviour
    /// (Windows picks), and the unacceptable one is Nova confidently forcing a
    /// display into garbage.
    #[test]
    fn a_damaged_baseline_line_is_skipped_not_guessed() {
        let text = "\
# a comment
\\\\.\\DISPLAY1=2560x1440@60
this line is nonsense
\\\\.\\DISPLAY2=x1080@60
\\\\.\\DISPLAY3=1920x1080@
\\\\.\\DISPLAY4=0x0@60

\\\\.\\DISPLAY5=1920x1080@144
";
        let parsed = parse_baseline(text);
        assert_eq!(parsed.len(), 2, "only the two well-formed lines survive: {parsed:?}");
        assert_eq!(parsed[0].device, "\\\\.\\DISPLAY1");
        assert_eq!((parsed[1].width, parsed[1].height, parsed[1].refresh_hz), (1920, 1080, 144));
    }

    /// Windows programs a nominal 60 Hz mode as 59.951 Hz and reports it back
    /// rounded to 60, but a 59 can also come back off a different timing. An
    /// exact refresh comparison would therefore re-assert the mode on every
    /// single teardown — a visible mode flicker forever — so the comparison
    /// carries the same tolerance `force_resolution` verifies its own commits
    /// with. Size, by contrast, must be exact: 1024x768 vs 2560x1440 is the
    /// bug this exists to catch.
    #[test]
    fn baseline_comparison_tolerates_rounded_refresh_but_not_size() {
        let want = PhysicalMode {
            device: "\\\\.\\DISPLAY1".into(), width: 2560, height: 1440, refresh_hz: 60,
        };
        assert!(want.matches(2560, 1440, 60), "the identical mode is a no-op");
        assert!(want.matches(2560, 1440, 59), "59.951Hz rounds to 59 or 60 — both are this mode");
        assert!(!want.matches(2560, 1440, 120), "a real refresh change must be re-asserted");
        assert!(!want.matches(1024, 768, 60), "the measured failure mode must never look like a match");
        assert!(!want.matches(2560, 1440, 0), "an unknown refresh is not a match");
    }

    /// Proves the repair half of the physical-mode fix against the real
    /// display, which no unit test can: capture the baseline, knock the
    /// monitor into a different mode the way a topology re-light does, then
    /// assert that `reassert_physical_baseline` puts it back and says so.
    ///
    /// `#[ignore]`d because it visibly changes the desktop resolution for a
    /// second — same convention as the live devnode tests below. Run it
    /// explicitly:
    ///   `cargo test -p nova-server --lib physical_mode_restore_live -- --ignored --nocapture`
    ///
    /// Leaves the desktop where it found it on success AND on the assertion
    /// failure path, because a test that fails by stranding the operator at
    /// 1024x768 is worse than no test.
    /// Proves the undocumented SET_SDR_WHITE_LEVEL call against a REAL display
    /// in Advanced Color, by writing back the level it already has — so the
    /// call's success and the read-back are both exercised and nothing on
    /// screen changes. Pass the display as NOVA_SDR_TEST_DISPLAY (default
    /// `\\.\DISPLAY1`); it must be in HDR, or the setter rightly does nothing.
    #[test]
    #[ignore = "talks to a real HDR display — run explicitly"]
    fn sdr_white_level_set_round_trips_live() {
        let device = std::env::var("NOVA_SDR_TEST_DISPLAY")
            .unwrap_or_else(|_| r"\\.\DISPLAY1".to_string());
        let before = VirtualDisplay::query_sdr_white_level(&device)
            .expect("no SDR white level readable on that display");
        let nits = (before * 80.0).round() as u16;
        let line = VirtualDisplay::apply_sdr_white_level(&device, nits)
            .expect("display is not in Advanced Color, so nothing was set");
        println!("{line}");
        assert!(line.starts_with("🔆"), "the SET call failed: {line}");
        let after = VirtualDisplay::query_sdr_white_level(&device).unwrap();
        assert!((after - before).abs() < 0.02, "level moved: {before} -> {after}");
    }

    /// Read-only: the search `--install-vdd` / `--uninstall-vdd` rely on finds
    /// the installed driver's device, and agrees with the present-only lookup
    /// the rest of this module uses. Needs a box with MttVDD installed.
    #[test]
    #[ignore = "needs the virtual display driver installed — run explicitly"]
    fn vdd_device_search_live() {
        let mut all = 0u32;
        VirtualDisplay::for_each_vdd_device(|_, _| all += 1).expect("enumerate devices");
        assert!(all >= 1, "no {VDD_HARDWARE_ID} device found — is the driver installed?");
        assert!(VirtualDisplay::find_devnode().is_some(), "present-only lookup disagrees");
        let inf = VirtualDisplay::new().bundled_inf();
        println!("{VDD_HARDWARE_ID} devices: {all}; bundled INF: {inf:?}");
    }

    #[test]
    #[ignore = "changes the real display mode for ~2s — run explicitly"]
    fn physical_mode_restore_live() {
        let vd = VirtualDisplay::new();
        vd.capture_physical_baseline("live test");

        let baseline = VirtualDisplay::physical_baseline();
        let Some(want) = baseline.first().cloned() else {
            println!("no physical display to test against — skipping");
            return;
        };
        // Skip rather than fail when the baseline's display is not currently
        // lit: mid-stream the desktop is headless on the virtual display, and a
        // diagnostic that panics because it was run at the wrong moment teaches
        // nothing.
        if !vd
            .enumerate_displays()
            .iter()
            .any(|d| d.device_name.eq_ignore_ascii_case(&want.device))
        {
            println!("{} is not in the active topology (streaming?) — skipping", want.device);
            return;
        }
        // Pick a mode that is definitely different and definitely supported:
        // half-size, which every scaler accepts, at the same refresh.
        let (probe_w, probe_h) = (want.width / 2, want.height / 2);
        println!(
            "baseline {} {}x{}@{}Hz — knocking it to {probe_w}x{probe_h} then restoring",
            want.device, want.width, want.height, want.refresh_hz
        );

        VirtualDisplay::force_resolution(&want.device, probe_w, probe_h, want.refresh_hz);
        let knocked = vd
            .enumerate_displays()
            .into_iter()
            .find(|d| d.device_name.eq_ignore_ascii_case(&want.device))
            .expect("display still enumerates after the probe mode set");
        if knocked.width == want.width {
            println!("the probe mode was refused ({probe_w}x{probe_h} unsupported?) — nothing to restore, skipping");
            return;
        }
        assert_eq!((knocked.width, knocked.height), (probe_w, probe_h), "probe mode did not take");

        vd.reassert_physical_baseline("live test");

        let after = vd
            .enumerate_displays()
            .into_iter()
            .find(|d| d.device_name.eq_ignore_ascii_case(&want.device))
            .expect("display still enumerates after the restore");
        if !want.matches(after.width, after.height, after.refresh_hz) {
            // Put it back by hand before failing — see the doc comment.
            VirtualDisplay::force_resolution(&want.device, want.width, want.height, want.refresh_hz);
            panic!(
                "reassert_physical_baseline left {} at {}x{}@{}Hz, expected {}x{}@{}Hz",
                want.device, after.width, after.height, after.refresh_hz,
                want.width, want.height, want.refresh_hz,
            );
        }
        println!("restored to {}x{}@{}Hz ✅", after.width, after.height, after.refresh_hz);
    }

    /// Read-only sanity check against the real device tree — run with
    /// `cargo test virtual_display -- --nocapture` to confirm SetupAPI
    /// detection compiles and runs without admin rights. Does NOT install
    /// anything, so its result depends on whatever state this dev box is
    /// already in (informational, not pass/fail).
    #[test]
    fn detect_vdd_devnode() {
        let vd = VirtualDisplay::new();
        println!("install_dir:  {}", vd.install_dir.display());
        println!("is_installed: {}", vd.is_installed());
        println!("is_enabled:   {}", vd.is_enabled());
    }

    /// Recursively copies `src` into `dst`, creating directories as needed.
    /// Test-only helper to stage the local reference VDD package without
    /// relying on `download_release_package`'s (unverified) URL.
    fn copy_dir_recursive(src: &Path, dst: &Path) -> std::io::Result<()> {
        std::fs::create_dir_all(dst)?;
        for entry in std::fs::read_dir(src)? {
            let entry = entry?;
            let src_path = entry.path();
            let dst_path = dst.join(entry.file_name());
            if src_path.is_dir() {
                copy_dir_recursive(&src_path, &dst_path)?;
            } else {
                std::fs::copy(&src_path, &dst_path)?;
            }
        }
        Ok(())
    }

    /// LIVE driver install round-trip. Stages the local reference package
    /// (`C:\VDD.Control.25.7.23`) into `install_dir` so
    /// `download_release_package` is skipped, then calls the real
    /// `ensure_installed()`. This WILL pop a UAC prompt and, if approved,
    /// installs the MttVDD driver/devnode on this machine.
    ///
    /// Run explicitly: `cargo test virtual_display::tests::install_vdd_live
    /// -- --ignored --nocapture --test-threads=1`
    #[test]
    #[ignore = "performs a real elevated driver install — run explicitly"]
    fn install_vdd_live() {
        let mut vd = VirtualDisplay::new();

        let src = Path::new(r"C:\VDD.Control.25.7.23");
        assert!(src.exists(), "local reference package missing: {}", src.display());

        println!("Staging {} -> {}", src.display(), vd.install_dir.display());
        copy_dir_recursive(src, &vd.install_dir).expect("stage local VDD package");

        println!("install_dir:        {}", vd.install_dir.display());
        println!("is_installed before: {}", vd.is_installed());

        let result = vd.ensure_installed();
        println!("ensure_installed() -> {:?}", result);

        println!("is_installed after:  {}", vd.is_installed());
        println!("is_enabled after:    {}", vd.is_enabled());

        assert!(result.is_ok(), "ensure_installed failed: {:?}", result);
        assert!(vd.is_installed(), "Root\\MttVDD not present after install");
    }

    /// LIVE enable/disable round-trip against the `Root\MttVDD` devnode.
    /// Requires the driver to already be installed (run `install_vdd_live`
    /// first). Disables the devnode, confirms `is_enabled() == false`, then
    /// re-enables it and confirms `is_enabled() == true`. May pop a UAC
    /// prompt per toggle if Nova isn't already running elevated.
    ///
    /// Run explicitly: `cargo test virtual_display::tests::toggle_vdd_live
    /// -- --ignored --nocapture --test-threads=1`
    #[test]
    #[ignore = "performs a real elevated devnode enable/disable — run explicitly"]
    fn toggle_vdd_live() {
        let mut vd = VirtualDisplay::new();
        assert!(vd.is_installed(), "Root\\MttVDD not installed — run install_vdd_live first");

        println!("is_enabled before: {}", vd.is_enabled());

        let disable_result = vd.set_enabled(false);
        println!("set_enabled(false) -> {:?}", disable_result);
        println!("is_enabled after disable: {}", vd.is_enabled());
        assert!(disable_result.is_ok(), "disable failed: {:?}", disable_result);
        assert!(!vd.is_enabled(), "devnode still enabled after set_enabled(false)");

        let enable_result = vd.set_enabled(true);
        println!("set_enabled(true) -> {:?}", enable_result);
        println!("is_enabled after enable: {}", vd.is_enabled());
        assert!(enable_result.is_ok(), "enable failed: {:?}", enable_result);
        assert!(vd.is_enabled(), "devnode still disabled after set_enabled(true)");
    }

    /// `patch_vdd_settings_xml` against a copy of the real bundled template
    /// (`Dependencies\vdd_settings.xml`, which ships with `30Hz`-only entries
    /// for the standard resolutions and a `<global>` list including 60Hz):
    ///   - 1920x1080@60 — resolution already present (@30), 60 already in
    ///     `<global>` → expect no change.
    ///   - 3440x1440@100 — neither present → expect both inserted, and the
    ///     result re-patches cleanly (idempotent on a second pass).
    #[test]
    fn patch_vdd_settings_xml_fixture() {
        let dir = std::env::temp_dir().join(format!("nova_vdd_test_{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("create temp dir");
        let path = dir.join("vdd_settings.xml");

        // The repository's copy of upstream's template (VDD.Control 25.7.23,
        // byte-identical), so the test runs on any checkout, CI included.
        let template = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join(r"..\VirtualDisplayDriver\Dependencies\vdd_settings.xml");
        assert!(template.exists(), "reference template missing: {}", template.display());
        let template = template.as_path();
        std::fs::copy(template, &path).expect("copy template");

        // Already present (resolution @30 exists, 60 already a global rate)
        // -> no change.
        let changed = VirtualDisplay::patch_vdd_settings_xml(&path, 1920, 1080, 60).expect("patch (no-op case)");
        assert!(!changed, "1920x1080@60 should already be satisfied by the template");

        // Neither the (width,height) nor the refresh rate exist yet -> both
        // get appended.
        let changed = VirtualDisplay::patch_vdd_settings_xml(&path, 3440, 1440, 100).expect("patch (insert case)");
        assert!(changed, "3440x1440@100 should be newly inserted");

        let xml = std::fs::read_to_string(&path).expect("read patched xml");
        assert!(VirtualDisplay::xml_has_resolution(&xml, 3440, 1440), "3440x1440 resolution missing after patch");
        assert!(VirtualDisplay::xml_has_global_refresh_rate(&xml, 100), "100Hz missing from <global> after patch");
        println!("patched xml:\n{xml}");

        // Re-running with the same target is now a no-op.
        let changed = VirtualDisplay::patch_vdd_settings_xml(&path, 3440, 1440, 100).expect("patch (idempotent case)");
        assert!(!changed, "second patch with the same mode should be a no-op");

        let _ = std::fs::remove_dir_all(&dir);
    }

    /// LIVE `configure_mode` round-trip: requires the driver to already be
    /// installed (run `install_vdd_live` first). Patches the bundled
    /// `vdd_settings.xml` for 2560x1440@120 and points `VDDPATH` at it,
    /// then re-reads both back to confirm. May pop a UAC prompt if Nova
    /// isn't already running elevated and `VDDPATH` isn't already set
    /// correctly.
    ///
    /// Run explicitly: `cargo test virtual_display::tests::configure_mode_live
    /// -- --ignored --nocapture --test-threads=1`
    #[test]
    #[ignore = "may pop a UAC prompt to set HKLM\\...\\VDDPATH — run explicitly"]
    fn configure_mode_live() {
        let vd = VirtualDisplay::new();
        assert!(vd.is_installed(), "Root\\MttVDD not installed — run install_vdd_live first");

        let result = vd.configure_mode(2560, 1440, 120);
        println!("configure_mode(2560, 1440, 120) -> {:?}", result);
        assert!(result.is_ok(), "configure_mode failed: {:?}", result);

        let settings_path = vd.vdd_settings_path();
        let xml = std::fs::read_to_string(&settings_path).expect("read settings after configure_mode");
        assert!(VirtualDisplay::xml_has_resolution(&xml, 2560, 1440), "2560x1440 missing from {}", settings_path.display());
        assert!(VirtualDisplay::xml_has_global_refresh_rate(&xml, 120), "120Hz missing from <global> in {}", settings_path.display());

        let registry_dir = VirtualDisplay::read_vddpath_registry();
        println!("VDDPATH registry: {:?}", registry_dir);
        assert_eq!(registry_dir.as_deref(), settings_path.parent(), "VDDPATH should point at the settings directory");
    }

    /// DIAGNOSTIC: dumps every mode `EnumDisplaySettingsW` reports for the
    /// live virtual display, to debug why `ChangeDisplaySettingsExW` rejects
    /// a given width/height/refresh combination.
    ///
    /// Run explicitly: `cargo test virtual_display::tests::enum_modes_diagnostic
    /// -- --ignored --nocapture --test-threads=1`
    #[test]
    #[ignore = "diagnostic only — run explicitly"]
    fn enum_modes_diagnostic() {
        let device_name = VirtualDisplay::find_virtual_display_device_name().expect("virtual display not found in GDI enumeration");
        println!("virtual display device name: {device_name}");

        let name_w: Vec<u16> = device_name.encode_utf16().chain(std::iter::once(0)).collect();

        let mut current = DEVMODEW { dmSize: std::mem::size_of::<DEVMODEW>() as u16, ..Default::default() };
        unsafe { EnumDisplaySettingsW(PCWSTR(name_w.as_ptr()), ENUM_CURRENT_SETTINGS, &mut current) };
        println!(
            "current: {}x{}@{}Hz bpp={} fields={:?}",
            current.dmPelsWidth, current.dmPelsHeight, current.dmDisplayFrequency, current.dmBitsPerPel, current.dmFields
        );

        let mut i = 0u32;
        loop {
            let mut mode = DEVMODEW { dmSize: std::mem::size_of::<DEVMODEW>() as u16, ..Default::default() };
            let ok = unsafe { EnumDisplaySettingsW(PCWSTR(name_w.as_ptr()), windows::Win32::Graphics::Gdi::ENUM_DISPLAY_SETTINGS_MODE(i), &mut mode) };
            if !ok.as_bool() {
                break;
            }
            println!(
                "mode {i}: {}x{}@{}Hz bpp={}",
                mode.dmPelsWidth, mode.dmPelsHeight, mode.dmDisplayFrequency, mode.dmBitsPerPel
            );
            i += 1;
        }
        println!("total modes: {i}");
    }

    /// DIAGNOSTIC: issues a no-op `CDS_SET_PRIMARY` call on the display
    /// that's *already* primary (position unchanged at (0,0)) to isolate
    /// whether `ChangeDisplaySettingsExW`/`CDS_SET_PRIMARY`/`CDS_NORESET`
    /// works at all on this system, independent of the virtual display.
    ///
    /// Run explicitly: `cargo test virtual_display::tests::set_primary_noop_diagnostic
    /// -- --ignored --nocapture --test-threads=1`
    #[test]
    #[ignore = "diagnostic only — run explicitly"]
    fn set_primary_noop_diagnostic() {
        let snapshot = VirtualDisplay::snapshot_current_primary().expect("snapshot current primary");
        println!(
            "current primary: {} ({}x{}@{}Hz at {:?})",
            snapshot.device_name, snapshot.width, snapshot.height, snapshot.refresh_hz, snapshot.position
        );
        assert_eq!(snapshot.position, (0, 0), "current primary should already be at (0,0)");

        let name_w: Vec<u16> = snapshot.device_name.encode_utf16().chain(std::iter::once(0)).collect();
        let mut mode = DEVMODEW { dmSize: std::mem::size_of::<DEVMODEW>() as u16, ..Default::default() };
        unsafe { EnumDisplaySettingsW(PCWSTR(name_w.as_ptr()), ENUM_CURRENT_SETTINGS, &mut mode) };

        mode.dmFields = DM_POSITION;
        mode.Anonymous1.Anonymous2.dmPosition = POINTL { x: 0, y: 0 };

        let result = unsafe {
            ChangeDisplaySettingsExW(
                PCWSTR(name_w.as_ptr()),
                Some(&mode),
                HWND(std::ptr::null_mut()),
                CDS_UPDATEREGISTRY | CDS_SET_PRIMARY | CDS_NORESET,
                None,
            )
        };
        println!("no-op CDS_SET_PRIMARY on {} -> DISP_CHANGE {}", snapshot.device_name, result.0);

        let apply = unsafe { ChangeDisplaySettingsExW(PCWSTR::null(), None, HWND(std::ptr::null_mut()), CDS_TYPE(0), None) };
        println!("apply -> DISP_CHANGE {}", apply.0);

        // Same no-op, but without CDS_NORESET (applies immediately, no
        // separate apply call needed) — isolates whether CDS_NORESET is the
        // problem.
        let result2 = unsafe {
            ChangeDisplaySettingsExW(
                PCWSTR(name_w.as_ptr()),
                Some(&mode),
                HWND(std::ptr::null_mut()),
                CDS_UPDATEREGISTRY | CDS_SET_PRIMARY,
                None,
            )
        };
        println!("no-op CDS_SET_PRIMARY (no NORESET) on {} -> DISP_CHANGE {}", snapshot.device_name, result2.0);
    }

    /// DIAGNOSTIC, read-only: dumps the active CCD topology
    /// (`QueryDisplayConfig(QDC_ONLY_ACTIVE_PATHS)`), resolving each source's
    /// GDI device name and current position, and cross-checks that the
    /// source at `(0, 0)` matches [`snapshot_current_primary`]'s GDI-reported
    /// primary. Makes no `SetDisplayConfig` calls — safe to run anytime,
    /// including remotely.
    ///
    /// Run explicitly: `cargo test virtual_display::tests::query_ccd_topology_diagnostic
    /// -- --ignored --nocapture --test-threads=1`
    #[test]
    #[ignore = "diagnostic only — run explicitly"]
    fn query_ccd_topology_diagnostic() {
        let (paths, modes) = VirtualDisplay::query_active_topology().expect("query active CCD topology");
        println!("active paths: {}", paths.len());

        let mut origin_name: Option<String> = None;
        for (i, path) in paths.iter().enumerate() {
            let idx = unsafe { path.sourceInfo.Anonymous.modeInfoIdx } as usize;
            if idx >= modes.len() || modes[idx].infoType != DISPLAYCONFIG_MODE_INFO_TYPE_SOURCE {
                println!("path {i}: source modeInfoIdx {idx} out of range / not a source mode — skipping");
                continue;
            }
            let name = VirtualDisplay::gdi_device_name_for_source(path.sourceInfo.adapterId, path.sourceInfo.id);
            let mode = unsafe { modes[idx].Anonymous.sourceMode };
            println!(
                "path {i}: gdi={:?} adapterId={:?} sourceId={} pos=({},{}) size={}x{}",
                name, path.sourceInfo.adapterId, path.sourceInfo.id, mode.position.x, mode.position.y, mode.width, mode.height
            );
            if mode.position.x == 0 && mode.position.y == 0 {
                origin_name = name;
            }
        }

        let gdi_primary = VirtualDisplay::snapshot_current_primary().expect("snapshot current primary");
        println!("GDI-reported primary: {}", gdi_primary.device_name);
        println!("CCD source at (0,0):  {:?}", origin_name);
        assert_eq!(origin_name.as_deref(), Some(gdi_primary.device_name.as_str()), "CCD (0,0) source should match the GDI primary");
    }

    /// LIVE end-to-end `activate_for_stream`/`deactivate_after_stream` round
    /// trip: requires the driver to already be installed (run
    /// `install_vdd_live` first). Activates a 1920x1080@60 virtual desktop
    /// session, confirms the virtual monitor becomes the GDI primary at the
    /// target mode, then deactivates and confirms the original primary is
    /// restored. Swaps the live desktop primary display twice — expect the
    /// screen to flicker/rearrange during this test.
    ///
    /// Run explicitly: `cargo test virtual_display::tests::activate_deactivate_stream_live
    /// -- --ignored --nocapture --test-threads=1`
    #[test]
    #[ignore = "swaps the live desktop primary display — run explicitly"]
    fn activate_deactivate_stream_live() {
        let mut vd = VirtualDisplay::new();
        assert!(vd.is_installed(), "Root\\MttVDD not installed — run install_vdd_live first");

        let original_primary = VirtualDisplay::snapshot_current_primary().expect("snapshot original primary");
        println!(
            "original primary: {} ({}x{}@{}Hz at {:?})",
            original_primary.device_name, original_primary.width, original_primary.height, original_primary.refresh_hz, original_primary.position
        );

        let activate_result = vd.activate_for_stream(1920, 1080, 60);
        println!("activate_for_stream(1920, 1080, 60) -> {:?}", activate_result);
        assert!(activate_result.is_ok(), "activate_for_stream failed: {:?}", activate_result);
        assert!(vd.active, "vd.active should be true after activate_for_stream");

        let virtual_device = vd.active_device_name().expect("active_device_name set after activate").to_string();
        println!("virtual device is now primary: {virtual_device}");

        let new_primary = VirtualDisplay::snapshot_current_primary().expect("snapshot new primary");
        assert_eq!(new_primary.device_name, virtual_device, "virtual display should be the new GDI primary");
        assert_eq!((new_primary.width, new_primary.height, new_primary.refresh_hz), (1920, 1080, 60), "virtual display should be at the requested mode");

        let deactivate_result = vd.deactivate_after_stream();
        println!("deactivate_after_stream() -> {:?}", deactivate_result);
        assert!(deactivate_result.is_ok(), "deactivate_after_stream failed: {:?}", deactivate_result);
        assert!(!vd.active, "vd.active should be false after deactivate_after_stream");
        assert!(vd.active_device_name().is_none(), "active_device_name should be cleared after deactivate_after_stream");

        let restored_primary = VirtualDisplay::snapshot_current_primary().expect("snapshot restored primary");
        assert_eq!(restored_primary.device_name, original_primary.device_name, "original display should be primary again");
    }
}
