// Nova Server — elevated tray-resident application.
//
// Deployment model (Task Scheduler, NOT Windows Service):
//   --install    → registers a "NovaServerBoot" At-Logon / Highest-Privileges
//                  scheduled task, migrates/removes any old task names, cleans
//                  up any SCM service remnant, and runs the Ghost Protocol
//                  (removes stale nova_shim.dll copies from System32/SysWOW64).
//   --uninstall  → removes the task and kills any running instance.
//   (no flag)    → normal tray run; called by the scheduled task on logon.
//
// Why not a Windows Service?
//   Services run in Session 0 (isolated from the interactive desktop).
//   DXGI Desktop Duplication, the D3D11 Video Processor, and Windows Graphics
//   Capture ALL require the interactive session (Session 1+).  In Session 0
//   they return E_ACCESSDENIED — the encoder writes uninitialized texture
//   data → "half-green / half-smeared" stream corruption.
//
// Why Task XML instead of schtasks /create flags?
//   `schtasks /create` without an explicit /ru resolves ambiguously on some
//   Windows 11 builds and can default to SYSTEM (Session 0).  The XML path
//   lets us set <LogonType>InteractiveToken</LogonType> — the exact COM-level
//   flag that forces the task into the user's interactive session — plus
//   <UserId> scoped to the installing account and a 5-second startup delay
//   so DWM/WGC have time to initialise before Nova binds its capture session.

#![windows_subsystem = "windows"]

fn main() {
    // ── DPI awareness ─────────────────────────────────────────────────────────
    // The manifest already declares PerMonitorV2 awareness (nova-server.manifest,
    // compiled in by build.rs via rc.exe), which fires before this line.  This
    // runtime call is belt-and-suspenders: it ensures DPI awareness is active
    // even if an older copy of the manifest was embedded, or if the exe is
    // launched in a way that bypasses the manifest (e.g. some debuggers).
    //
    // Why this matters:
    //   On a 4K display at 200% scaling, without DPI awareness Windows lies to
    //   GetMonitorInfoW and DXGI, reporting 1920×1080 instead of 3840×2160.
    //   The WGC frame pool is created at the scaled-down "logical" size while
    //   NVENC is initialised at the true physical size — the frame fills only
    //   the top-left quarter of the encode buffer; the rest is uninitialised
    //   memory, producing exactly the "top-right smear / bottom-half green"
    //   artefact observed when running as an installed Task Scheduler entry.
    //
    // SetProcessDpiAwarenessContext returns FALSE / ERROR_ACCESS_DENIED when
    // awareness is already set (e.g. from the manifest) — that's fine, ignore.
    unsafe {
        use windows::Win32::UI::HiDpi::{
            SetProcessDpiAwarenessContext,
            DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
        };
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
    }

    let args: Vec<String> = std::env::args().collect();

    // `--skip-vdd-cycle`, `--system-token <n>`, `--system-fallback`, and
    // `--worker` are modifier flags service.rs can combine on one spawned
    // command line (e.g. `--system-token 123 --skip-vdd-cycle --worker`),
    // so all four are scanned order-independently up front rather than
    // matched positionally against argv[1] below. A positional match meant
    // `--worker` always lost to whichever primary-mode flag service.rs put
    // first on the line — the process fell through to the monolithic
    // run_host() with a stray trailing `--worker` that only clap ever saw
    // (and rejected with "unexpected argument"), so run_worker() was never
    // actually reachable from a service-spawned process.
    if args.iter().any(|a| a == "--skip-vdd-cycle") {
        nova_server::service::set_skip_vdd_cycle();
    }
    if let Some(pos) = args.iter().position(|a| a == "--system-token") {
        if let Some(raw) = args.get(pos + 1).and_then(|s| s.parse::<isize>().ok()) {
            nova_server::service::set_system_impersonation_token(raw);
        }
    }
    if args.iter().any(|a| a == "--system-fallback") {
        nova_server::service::set_running_as_system_fallback();
    }
    let is_worker = args.iter().any(|a| a == "--worker");
    let is_input_helper = args.iter().any(|a| a == "--system-input-helper");

    match args.get(1).map(String::as_str) {
        Some("--install") => {
            // Init the file logger so install output lands in nova.log even
            // though there is no console (windows_subsystem = "windows").
            nova_server::debug::init_debug_logger();
            println!("=== Nova Install ===");
            match install_task() {
                Ok(()) => nova_server::debug::exit(0),
                Err(e) => {
                    println!("❌ Install failed: {}", e);
                    nova_server::debug::exit(1);
                }
            }
        }

        Some("--uninstall") => {
            nova_server::debug::init_debug_logger();
            println!("=== Nova Uninstall ===");
            match uninstall_task() {
                Ok(()) => nova_server::debug::exit(0),
                Err(e) => {
                    println!("❌ Uninstall failed: {}", e);
                    nova_server::debug::exit(1);
                }
            }
        }

        // ── Microphone Stage 0 probe ──────────────────────────────────────────
        // `--mic-probe <render|listen> <device> <seconds> <log path>`
        //
        // Answers whether the Master (LocalSystem, Session 0) may render audio
        // that a user-session application can capture, which decides whether the
        // microphone renderer needs an IPC hop to the Worker. Run twice — once
        // as the user as a control, once as SYSTEM — because a null result on
        // its own cannot distinguish session isolation from a broken probe.
        //
        // Takes a log path rather than printing: this binary has no console, and
        // the run that matters has no session to show one in.
        Some("--mic-probe") => {
            let mode = args.get(2).map(String::as_str).unwrap_or("");
            let device = args.get(3).cloned().unwrap_or_default();
            let seconds = args.get(4).and_then(|s| s.parse::<u64>().ok()).unwrap_or(5);
            let log = args.get(5).cloned().unwrap_or_else(|| {
                format!("C:\\Windows\\Temp\\nova-mic-probe-{mode}.log")
            });
            let code = match mode {
                "render" => nova_server::mic_probe::render(&device, seconds, &log),
                "listen" => nova_server::mic_probe::listen(&device, seconds, &log),
                // Drives the real renderer — Opus decode, jitter buffer, and
                // all — rather than writing PCM straight to WASAPI.
                "pipeline" => nova_server::mic_probe::pipeline(seconds, &log),
                // `--mic-probe default <device>` — point Windows' default
                // RECORDING device back at a real microphone. Lives here rather
                // than in its own subcommand because it is the other half of the
                // same diagnostic: `listen` tells you which endpoint can hear
                // you, and this makes that endpoint the default. See
                // `mic_probe::set_default_capture` for why VB-CABLE makes this
                // necessary.
                "default" => nova_server::mic_probe::set_default_capture(&device, &log),
                _ => {
                    nova_server::debug::init_debug_logger();
                    println!("usage: --mic-probe <render|listen|pipeline|default> <device> <seconds> <log path>");
                    1
                }
            };
            nova_server::debug::exit(code);
        }

        // ── SYSTEM launcher service (Phase 15.2c) ─────────────────────────────
        // The service runs as LocalSystem and spawns the host (the no-arg mode
        // above) into the interactive console session with an elevated token.
        // Deployment is not switched to it yet — these are opt-in.
        Some("--service") => {
            // Invoked by the SCM. Blocks in the dispatcher until the service
            // stops. Its OWN log file (nova-service.log) — never nova.log, which
            // the spawned host owns; a shared file would leave the host unable to
            // open its log (sharing) and its startup errors invisible.
            nova_server::debug::init_service_logger();
            // A starting Master owns the machine's Nova processes, so anything
            // still running is a leftover from the previous run — and a
            // leftover Master holding UDP 47999 made this one's Moonlight
            // control port fail to bind (live 2026-11-15, repeatedly: the old
            // process outlived even its own TerminateProcess). Killing it from
            // outside works at once, so do it here, before any port is bound.
            // No Worker of THIS service exists yet; the SCM starts us first.
            match kill_other_nova_instances() {
                Some(0) => println!("🧹 Service start: ended leftover Nova process(es) from the previous run"),
                Some(_) | None => {} // taskkill: 128 = nothing to end
            }
            if let Err(e) = nova_server::service::run_service_dispatcher() {
                println!("❌ Service dispatcher failed: {e}");
                nova_server::debug::exit_hard(1);
            }
            // The dispatcher returns once the service reported STOPPED, i.e.
            // after every teardown already ran. A normal exit can hang in DLL
            // detach code and leave this Master holding its ports while the
            // SCM starts the next one — see debug::exit_hard.
            println!("🛑 Service dispatcher returned — ending the Master process");
            nova_server::debug::exit_hard(0);
        }

        Some("--install-service") => {
            nova_server::debug::init_debug_logger();
            println!("=== Nova Service Install ===");
            // Same stale-DLL cleanup the task installer does — a copy of
            // nova_shim.dll left in System32/SysWOW64 shadows the real one.
            ghost_protocol_purge_dll();
            let exe = std::env::current_exe()
                .map(|p| p.to_string_lossy().into_owned())
                .unwrap_or_default();
            // Remove the scheduled task as part of install so the service and
            // task can never both spawn a host.
            let remove_task = || {
                let _ = uninstall_task();
            };
            match nova_server::service::install_service(&exe, remove_task) {
                Ok(()) => nova_server::debug::exit(0),
                Err(e) => {
                    println!("❌ Service install failed: {e}");
                    nova_server::debug::exit(1);
                }
            }
        }

        // Virtual display driver install/removal, run by the installer and
        // uninstaller. Native SetupAPI in-process (virtual_display.rs), which
        // is why the installer no longer ships Microsoft's devcon.exe.
        Some("--install-vdd") => {
            nova_server::debug::init_debug_logger();
            println!("=== Nova Virtual Display Driver Install ===");
            match nova_server::install_vdd_driver() {
                Ok(reboot) => {
                    println!("✅ Virtual Display Driver installed (Root\\MttVDD){}",
                        if reboot { " — Windows asks for a restart to finish" } else { "" });
                    nova_server::debug::exit(0);
                }
                Err(e) => {
                    println!("❌ Virtual Display Driver install failed: {e}");
                    nova_server::debug::exit(1);
                }
            }
        }

        // `--configure-network --upnp=on|off --wake-on-lan=on|off`: the
        // installer's opt-out checkboxes, written to nova.toml before the
        // service first starts. A flag left out counts as "on", the default.
        Some("--configure-network") => {
            nova_server::debug::init_debug_logger();
            println!("=== Nova Network Choices ===");
            let choice = |flag: &str| -> Result<bool, String> {
                match args.iter().find_map(|a| a.strip_prefix(flag)) {
                    None | Some("on") => Ok(true),
                    Some("off") => Ok(false),
                    Some(other) => Err(format!("{flag}{other}: expected on or off")),
                }
            };
            let result = choice("--upnp=").and_then(|upnp| {
                choice("--wake-on-lan=").and_then(|wake| {
                    nova_server::configure_network(upnp, wake).map(|path| (upnp, wake, path))
                })
            });
            match result {
                Ok((upnp, wake, path)) => {
                    println!("✅ {}: upnp = {upnp}, wake_on_lan = {wake}", path.display());
                    nova_server::debug::exit(0);
                }
                Err(e) => {
                    println!("❌ Could not record network choices: {e}");
                    nova_server::debug::exit(1);
                }
            }
        }

        Some("--uninstall-vdd") => {
            nova_server::debug::init_debug_logger();
            println!("=== Nova Virtual Display Driver Removal ===");
            match nova_server::uninstall_vdd_driver() {
                Ok(n) => {
                    println!("✅ Removed {n} Root\\MttVDD device(s)");
                    nova_server::debug::exit(0);
                }
                Err(e) => {
                    println!("❌ Virtual Display Driver removal failed: {e}");
                    nova_server::debug::exit(1);
                }
            }
        }

        Some("--uninstall-service") => {
            nova_server::debug::init_debug_logger();
            println!("=== Nova Service Uninstall ===");
            match nova_server::service::uninstall_service() {
                Ok(()) => nova_server::debug::exit(0),
                Err(e) => {
                    println!("❌ Service uninstall failed: {e}");
                    nova_server::debug::exit(1);
                }
            }
        }

        // Worker process (Session-Survival Architecture): spawned by the
        // Master (the --service process) to connect to its IPC pipes and do
        // the actual capture/encode/audio/input work. Separate entry point
        // from run_host() — a Worker doesn't own the RTSP/control/pairing
        // servers Master now owns, so it can't just run the full monolithic
        // nova_server::run(). `--system-token`/`--system-fallback` (for
        // secure-desktop DDA impersonation, still needed Worker-side) were
        // already consumed by the order-independent scan above.
        // SYSTEM input helper: spawned by the Master service (as SYSTEM, into
        // the console session) for the duration of a secure-desktop
        // interlude, purely to inject Moonlight's mouse/keyboard into the
        // Winlogon/PIN screen — the one thing the interactive Worker's
        // SendInput cannot do, because UIPI judges the process's PRIMARY
        // token. See input.rs's UIPI note and service::spawn_input_helper.
        _ if is_input_helper => run_input_helper(),

        _ if is_worker => run_worker(),

        _ => {
            // A BARE launch (no flags at all) is the desktop / Start-menu
            // shortcut or a double-click. When NovaService is installed, that
            // means "turn Nova on": start the service and leave. Running the
            // monolithic host here instead — e.g. after a tray Quit stopped
            // the service — produced a Nova that clients could see but not
            // connect to (2026-11-15). Service-spawned hosts always carry a
            // flag, so they never take this branch.
            if args.len() == 1 {
                use nova_server::service::{request_service_start, ServiceStartRequest};
                match request_service_start() {
                    ServiceStartRequest::Started | ServiceStartRequest::AlreadyRunning => {
                        std::process::exit(0)
                    }
                    ServiceStartRequest::NotInstalled => {}
                    // Fall back to the standalone host rather than nothing.
                    ServiceStartRequest::Failed(_) => {}
                }
            }
            // Normal run — launched by the scheduled task on logon, spawned
            // by the service as a non-split host, or manually on a box with
            // no service. Any `--system-token`/`--system-fallback` flags were
            // already consumed above.
            run_host();
        }
    }
}

/// Runs the host (tokio runtime + `nova_server::run()`), exiting 1 on a clean
/// startup failure. Shared by the no-arg launch and the `--system-token` launch.
fn run_host() -> ! {
    let rt = tokio::runtime::Runtime::new().expect("tokio runtime");
    match rt.block_on(nova_server::run()) {
        Ok(()) => nova_server::debug::exit(0),
        Err(e) => {
            // run() returns Err when a critical resource is unavailable (no GPU,
            // no display, WGC unsupported, etc.). Log to nova.log (stdout is
            // already redirected there) and exit 1 — a clean failure, not a panic.
            println!("❌ Nova exited with error: {e:?}");
            nova_server::debug::exit(1);
        }
    }
}

/// Runs the SYSTEM input helper. Uses a **current-thread** runtime, not the
/// multi-threaded one: the helper's desktop attachment is thread-affine
/// thread-local state (`input.rs`), so its recv→inject loop must never migrate
/// between OS threads. A single-threaded reactor also keeps this short-lived
/// process about as light as a Windows process gets.
fn run_input_helper() -> ! {
    nova_server::debug::init_input_helper_logger();
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("tokio current-thread runtime");
    match rt.block_on(nova_server::run_input_helper()) {
        Ok(()) => nova_server::debug::exit(0),
        Err(e) => {
            println!("❌ Nova input helper exited with error: {e:?}");
            nova_server::debug::exit(1);
        }
    }
}

/// Runs the Worker (tokio runtime + `nova_server::run_worker()`). Same
/// exit-code convention as `run_host()`.
fn run_worker() -> ! {
    let rt = tokio::runtime::Runtime::new().expect("tokio runtime");
    match rt.block_on(nova_server::run_worker()) {
        Ok(()) => nova_server::debug::exit(0),
        Err(e) => {
            println!("❌ Nova worker exited with error: {e:?}");
            nova_server::debug::exit(1);
        }
    }
}

// ── Task identity ─────────────────────────────────────────────────────────────

/// The canonical scheduled-task name registered by --install.
const TASK_NAME: &str = "NovaServerBoot";

/// Legacy names from previous install strategies.  Swept during both --install
/// (to avoid leaving a defunct ghost task) and --uninstall (belt-and-suspenders).
const TASK_NAMES_LEGACY: &[&str] = &[
    "Nova Game Streaming",
    "NovaServer",
    "Nova Server",
];

// ── Scheduled-task install ────────────────────────────────────────────────────

fn install_task() -> Result<(), String> {
    let exe = std::env::current_exe()
        .map_err(|e| format!("Cannot resolve exe path: {e}"))?;
    let exe_str = exe.to_string_lossy().into_owned();

    // ── Ghost Protocol ────────────────────────────────────────────────────────
    // Old SCM-based installs sometimes copied nova_shim.dll into System32 or
    // SysWOW64.  Windows searches those directories before the exe directory,
    // so the stale copy gets loaded instead of the freshly-built one — causing
    // "half-green / half-smeared" frames.  Nuke it before registering the task.
    ghost_protocol_purge_dll();

    // ── Retire the old SCM service (if present) ───────────────────────────────
    println!("🔧 Cleaning up any old NovaServer SCM service...");
    let _ = run_hidden("sc", &["stop",   "NovaServer"]);
    let _ = run_hidden("sc", &["delete", "NovaServer"]);

    // ── Sweep legacy task names ───────────────────────────────────────────────
    // Removes stale entries from prior install strategies so Task Scheduler
    // stays clean and there is no ambiguity about which entry fires on logon.
    println!("🔧 Removing any prior task registrations...");
    for old_name in TASK_NAMES_LEGACY {
        let _ = run_hidden("schtasks", &["/delete", "/tn", old_name, "/f"]);
    }

    // ── Kill any running Nova instance ────────────────────────────────────────
    // Excludes THIS process — a blanket taskkill would terminate the installer.
    println!("🔧 Stopping any other running Nova instance...");
    kill_other_nova_instances();

    // ── Register NovaServerBoot via Task XML ──────────────────────────────────
    println!("📋 Registering scheduled task '{TASK_NAME}'...");
    register_task_xml(TASK_NAME, &exe_str)?;

    println!("✅ Scheduled task '{TASK_NAME}' registered.");
    println!("   Trigger : At Logon — current user only, 5-second startup delay");
    println!("   Session : InteractiveToken (Session 1+, full DWM/WGC access)");
    println!("   Level   : HighestAvailable (elevated token; no UAC prompt at boot)");
    println!("   Nova will start automatically next time you log on.");
    println!("   Uninstall: nova-server.exe --uninstall");
    Ok(())
}

/// Builds a Task Scheduler XML definition and registers it via `schtasks /create /xml`.
///
/// Using XML rather than `/sc /rl` flags gives us:
///   • `<LogonType>InteractiveToken</LogonType>` — the exact COM-level bit that
///     forces the task into the logged-on user's interactive session (Session 1+),
///     preventing the ambiguous-SYSTEM fallback that causes Session 0 binding.
///   • `<RunLevel>HighestAvailable</RunLevel>` — request the elevated token for
///     accounts in the Administrators group; no-op for standard accounts.
///   • `<UserId>` scoped to the installing account — trigger fires only for this
///     user, not any user, so a shared PC doesn't launch Nova on every logon.
///   • `<Delay>PT5S</Delay>` — 5-second grace period for DWM/WGC to settle
///     before Nova attempts to open a capture session.
///   • `<MultipleInstancesPolicy>IgnoreNew</MultipleInstancesPolicy>` — prevents
///     duplicate Nova processes if the task fires more than once.
///   • `<ExecutionTimeLimit>PT0S</ExecutionTimeLimit>` — no automatic timeout;
///     Nova is a long-running tray process and must not be killed by the scheduler.
fn register_task_xml(task_name: &str, exe_path: &str) -> Result<(), String> {
    // Resolve the current user as DOMAIN\Username (works for local, MS-account,
    // and domain accounts — matches what Task Scheduler expects in <UserId>).
    let username   = std::env::var("USERNAME")
        .unwrap_or_else(|_| "User".to_string());
    let userdomain = std::env::var("USERDOMAIN")
        .unwrap_or_else(|_| std::env::var("COMPUTERNAME").unwrap_or_else(|_| ".".to_string()));
    let full_user = format!("{userdomain}\\{username}");

    // Escape XML special characters in path and user strings.
    let safe_exe  = xml_escape(exe_path);
    let safe_user = xml_escape(&full_user);

    let xml = format!(r#"<?xml version="1.0" encoding="UTF-16"?>
<Task version="1.4" xmlns="http://schemas.microsoft.com/windows/2004/02/mit/task">
  <RegistrationInfo>
    <Description>Nova Game Streaming — auto-start at user logon</Description>
  </RegistrationInfo>
  <Triggers>
    <LogonTrigger>
      <Enabled>true</Enabled>
      <UserId>{safe_user}</UserId>
      <Delay>PT5S</Delay>
    </LogonTrigger>
  </Triggers>
  <Principals>
    <Principal id="Author">
      <UserId>{safe_user}</UserId>
      <!-- InteractiveToken: runs inside the user's interactive session (Session 1+).
           This is the flag that prevents Session 0 binding and gives the process
           access to the DWM compositor, WGC, and the D3D11 Video Processor. -->
      <LogonType>InteractiveToken</LogonType>
      <!-- HighestAvailable: request the elevated admin token when available.
           Needed for VDD devnode manipulation and ViGEmBus injection. -->
      <RunLevel>HighestAvailable</RunLevel>
    </Principal>
  </Principals>
  <Settings>
    <MultipleInstancesPolicy>IgnoreNew</MultipleInstancesPolicy>
    <DisallowStartIfOnBatteries>false</DisallowStartIfOnBatteries>
    <StopIfGoingOnBatteries>false</StopIfGoingOnBatteries>
    <AllowHardTerminate>true</AllowHardTerminate>
    <StartWhenAvailable>true</StartWhenAvailable>
    <RunOnlyIfNetworkAvailable>false</RunOnlyIfNetworkAvailable>
    <IdleSettings>
      <StopOnIdleEnd>false</StopOnIdleEnd>
      <RestartOnIdle>false</RestartOnIdle>
    </IdleSettings>
    <AllowStartOnDemand>true</AllowStartOnDemand>
    <Enabled>true</Enabled>
    <Hidden>false</Hidden>
    <RunOnlyIfIdle>false</RunOnlyIfIdle>
    <WakeToRun>false</WakeToRun>
    <!-- PT0S = no execution time limit; Nova is a long-running tray process. -->
    <ExecutionTimeLimit>PT0S</ExecutionTimeLimit>
    <Priority>4</Priority>
  </Settings>
  <Actions Context="Author">
    <Exec>
      <Command>{safe_exe}</Command>
    </Exec>
  </Actions>
</Task>"#);

    // schtasks /create /xml requires UTF-16 LE with BOM.
    let utf16: Vec<u16> = xml.encode_utf16().collect();
    let mut bytes = Vec::with_capacity(2 + utf16.len() * 2);
    bytes.extend_from_slice(&[0xFF, 0xFE]); // BOM
    for unit in &utf16 {
        bytes.push((*unit & 0xFF) as u8);
        bytes.push((*unit >> 8)   as u8);
    }

    let tmp_path = std::env::temp_dir().join("nova_task_reg.xml");
    std::fs::write(&tmp_path, &bytes)
        .map_err(|e| format!("Failed to write task XML to temp file: {e}"))?;

    let tmp_str = tmp_path.to_string_lossy().into_owned();
    let status = run_hidden("schtasks", &[
        "/create",
        "/tn",  task_name,
        "/xml", &tmp_str,
        "/f",
    ]).map_err(|e| format!("Failed to run schtasks: {e}"))?;

    // Clean up regardless of success.
    let _ = std::fs::remove_file(&tmp_path);

    if !status.success() {
        return Err(format!(
            "schtasks /create /xml exited with code {:?}. \
             Check nova.log for details. \
             Ensure --install is invoked with Administrator rights.",
            status.code()
        ));
    }

    println!("   Registered for user: {full_user}");
    Ok(())
}

/// Escapes the five XML predefined entities in a string.
fn xml_escape(s: &str) -> String {
    s.replace('&',  "&amp;")
     .replace('<',  "&lt;")
     .replace('>',  "&gt;")
     .replace('"',  "&quot;")
     .replace('\'', "&apos;")
}

// ── Ghost Protocol ─────────────────────────────────────────────────────────────
// Scans the locations where a misguided previous installer might have dropped
// nova_shim.dll and removes any copies found.  Runs with admin rights (the UAC
// manifest on the exe requests requireAdministrator) so the deletion succeeds.

fn ghost_protocol_purge_dll() {
    let win_root = std::env::var("SystemRoot").unwrap_or_else(|_| "C:\\Windows".to_string());
    let candidates = [
        format!(r"{win_root}\System32\nova_shim.dll"),
        format!(r"{win_root}\SysWOW64\nova_shim.dll"),
        format!(r"{win_root}\nova_shim.dll"),
    ];

    println!("👻 Ghost Protocol: scanning for stale nova_shim.dll copies...");
    let mut found = false;
    for path_str in &candidates {
        let p = std::path::Path::new(path_str);
        if p.exists() {
            found = true;
            match std::fs::remove_file(p) {
                Ok(()) => println!("   🗑  Deleted: {path_str}"),
                Err(e) => println!("   ⚠️  Could not delete {path_str} — {e}"),
            }
        }
    }
    if !found {
        println!("   ✅ No stale DLL copies found.");
    }
}

// ── Scheduled-task uninstall ──────────────────────────────────────────────────

fn uninstall_task() -> Result<(), String> {
    // Kill the running instance first so Inno Setup can delete the files.
    // Excludes THIS process (uninstall_task is also called from --install-service).
    println!("🔧 Stopping Nova...");
    kill_other_nova_instances();

    // Remove the canonical task name.
    println!("📋 Removing scheduled task '{TASK_NAME}'...");
    let _ = run_hidden("schtasks", &["/delete", "/tn", TASK_NAME, "/f"]);

    // Sweep all legacy names — belt-and-suspenders for partial / failed installs.
    for old_name in TASK_NAMES_LEGACY {
        let _ = run_hidden("schtasks", &["/delete", "/tn", old_name, "/f"]);
    }

    // Clean up any lingering SCM service from an even older install strategy.
    let _ = run_hidden("sc", &["stop",   "NovaServer"]);
    let _ = run_hidden("sc", &["delete", "NovaServer"]);

    println!("✅ Nova uninstalled.");
    println!("   Scheduled task removed; log file (nova.log) kept for reference.");
    Ok(())
}

// ── Helpers ───────────────────────────────────────────────────────────────────

/// Force-terminate any OTHER running `nova-server.exe` — but never this
/// process. `--install`, `--uninstall`, and `--install-service` all run inside
/// a `nova-server.exe`, so a blanket `taskkill /F /IM nova-server.exe` would
/// terminate the very process doing the install (observed: the install self-
/// killed before `CreateServiceW`). The `PID ne <self>` filter excludes us.
/// End every other `nova-server.exe`. Returns taskkill's exit code (0 = it
/// ended something; 128 = none were running), or `None` if it could not run.
fn kill_other_nova_instances() -> Option<i32> {
    let filter = format!("PID ne {}", std::process::id());
    run_hidden("taskkill", &["/F", "/IM", "nova-server.exe", "/FI", &filter])
        .ok()
        .and_then(|status| status.code())
}

/// Run a command without creating a visible console window.
///
/// `nova-server.exe` is compiled with `#![windows_subsystem = "windows"]`, so
/// it has no console of its own.  Without `CREATE_NO_WINDOW`, Windows creates a
/// new console window for every console-subsystem child process (schtasks, sc,
/// taskkill, powershell) — visible as brief black flashes during install.
fn run_hidden(program: &str, args: &[&str]) -> std::io::Result<std::process::ExitStatus> {
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    std::process::Command::new(program)
        .args(args)
        .creation_flags(CREATE_NO_WINDOW)
        .status()
}
