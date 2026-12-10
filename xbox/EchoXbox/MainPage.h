#pragma once
#include "MainPage.g.h"
#include "VideoRenderer.h"
#include "HevcDecoder.h"
#include "FfmpegHevcDecoder.h"
#include "EchoSession.h"
#include "HostDiscovery.h"
#include "InputBridge.h"

#include <memory>
#include <string>
#include <vector>

namespace winrt::EchoXbox::implementation
{
    struct MainPage : MainPageT<MainPage>
    {
        MainPage();
        ~MainPage();

        void OnHostSelectionChanged(IInspectable const&,
                                    Windows::UI::Xaml::Controls::SelectionChangedEventArgs const&);
        // Public because the XAML generates a call to it; the generated code is
        // not a friend of this class.
        void OnAppDrawerSizeChanged(IInspectable const&,
                                    Windows::UI::Xaml::SizeChangedEventArgs const&);

        // The Start menu.
        void OnActionStopClick(IInspectable const&, Windows::UI::Xaml::RoutedEventArgs const&);
        void OnActionStreamClick(IInspectable const&, Windows::UI::Xaml::RoutedEventArgs const&);
        void OnActionPairClick(IInspectable const&, Windows::UI::Xaml::RoutedEventArgs const&);

        // Settings, and what lives on it.
        void OnSettingsClick(IInspectable const&, Windows::UI::Xaml::RoutedEventArgs const&);
        void OnSettingsCloseClick(IInspectable const&, Windows::UI::Xaml::RoutedEventArgs const&);
        void OnHdrToggled(IInspectable const&, Windows::UI::Xaml::RoutedEventArgs const&);
        void OnSmoothPacingToggled(IInspectable const&, Windows::UI::Xaml::RoutedEventArgs const&);
        void OnLicensesClick(IInspectable const&, Windows::UI::Xaml::RoutedEventArgs const&);
        void OnLicensesCloseClick(IInspectable const&, Windows::UI::Xaml::RoutedEventArgs const&);
        void OnLicenseFfmpegClick(IInspectable const&, Windows::UI::Xaml::RoutedEventArgs const&);
        void OnLicenseOpusClick(IInspectable const&, Windows::UI::Xaml::RoutedEventArgs const&);
        void OnLicenseRustClick(IInspectable const&, Windows::UI::Xaml::RoutedEventArgs const&);
        void OnMicLevelChanged(IInspectable const&,
                               Windows::UI::Xaml::Controls::Primitives::RangeBaseValueChangedEventArgs const&);
        void OnBitrateChanged(IInspectable const&,
                              Windows::UI::Xaml::Controls::Primitives::RangeBaseValueChangedEventArgs const&);
        void OnRescanClick(IInspectable const&, Windows::UI::Xaml::RoutedEventArgs const&);

        void OnDiagnosticsClick(IInspectable const&, Windows::UI::Xaml::RoutedEventArgs const&);
        void OnDiagnosticsCloseClick(IInspectable const&, Windows::UI::Xaml::RoutedEventArgs const&);

        // The in-stream overlay.
        void OnResumeClick(IInspectable const&, Windows::UI::Xaml::RoutedEventArgs const&);
        void OnLeaveStreamClick(IInspectable const&, Windows::UI::Xaml::RoutedEventArgs const&);
        void OnMouseModeClick(IInspectable const&, Windows::UI::Xaml::RoutedEventArgs const&);
        void OnDecoderToggleClick(IInspectable const&, Windows::UI::Xaml::RoutedEventArgs const&);

        // The safety catch.
        void OnEndStreamCancelClick(IInspectable const&, Windows::UI::Xaml::RoutedEventArgs const&);
        void OnEndStreamConfirmClick(IInspectable const&, Windows::UI::Xaml::RoutedEventArgs const&);

    private:
        // Probes, HDMI mode, renderer, decoder, input, discovery — in that
        // order, because each depends on the one before and a failure should
        // name itself rather than surfacing three steps later.
        Windows::Foundation::IAsyncAction StartupAsync();
        bool StartRenderer();                 // UI thread
        // Replace a renderer that can no longer draw (device lost, or a stage
        // that failed before the first picture) and the decoder bound to its
        // device. UI thread; the caller closes any session first.
        bool RebuildRenderer();
        void StartInput();                    // UI thread
        void StartDiscovery();                // UI thread
        void StartStatsTimer();

        // ── The 4K design space ─────────────────────────────────────────────
        //
        // ChromeRoot is a fixed 3840x2160 canvas scaled to fit whatever logical
        // size the view actually has. See the note on the method.
        void ApplyChromeScale();              // UI thread

        // ── The dashboard's buttons, and where each one comes from ─────────
        //
        // They arrive by two different routes, and the split is not arbitrary:
        //
        //   Start  XAML. `OnChromeKeyDown` sees GamepadMenu through
        //          PreviewKeyDown, which tunnels from the root and so reaches
        //          the page before whatever has focus.
        //   A      the PAD THREAD, via `OnPadAccept`. XAML owns GamepadA for
        //          its own Accept handling and never routed it to the page at
        //          all — see the notes on OnChromeKeyDown and on
        //          InputBridge::SetSinks.
        void HookGestures();                  // UI thread, once
        bool PadOwnedByStream();              // UI thread: stream live, no panel open
        void OnChromeKeyDown(IInspectable const&, Windows::UI::Xaml::Input::KeyRoutedEventArgs const&);
        void OnChromeKeyUp(IInspectable const&, Windows::UI::Xaml::Input::KeyRoutedEventArgs const&);
        // The A button, from InputBridge's 250 Hz poll. Called on the PAD
        // THREAD; hops to the dispatcher before touching anything.
        void OnPadAccept();                   // any thread
        // Put the focus rect on a host row, after layout has had a chance to
        // create one. See the note on the definition.
        void FocusHostList();                 // UI thread
        // Not const: it asks the PIN panel whether it is up, and the generated
        // XAML accessors are non-const.
        bool GesturesArmed();                 // UI thread
        void FireSingleTap();                 // UI thread
        void FireDoubleTap();                 // UI thread
        void CancelPendingTap();              // UI thread

        void RefreshHostList();               // UI thread
        void UpdateHostState();               // UI thread

        // ── The app drawer ─────────────────────────────────────────────────
        //
        // Inline, in its own layout row under the host card — not a pop-up. It
        // animates its own Height, so the card above genuinely gives up the
        // space rather than being covered. Only ever open for a PAIRED host.
        void BuildAppMenu();                  // UI thread
        void ShowAppDrawer();                 // UI thread
        void HideAppDrawer();                 // UI thread
        void AnimateDrawer(double from, double to, bool openWhenDone);   // UI thread
        // True when the focus rect is on something inside the drawer, in which
        // case A belongs to that button and not to the gesture.
        bool FocusInsideDrawer();             // UI thread
        // Whether the selected host has a stored fingerprint. The drawer, and
        // both A gestures, are gated on it.
        bool SelectedHostPaired() const;      // UI thread

        // The Start menu, and settings.
        void ShowActionMenu();                // UI thread
        void HideActionMenu();                // UI thread
        void ShowSettings();                  // UI thread
        void HideSettings();                  // UI thread

        // The HDR10 preference. Stored in LocalSettings rather than beside the
        // paired hosts in `hosts.json`: this is a property of the CONSOLE and
        // the TV it is plugged into, not of any one host, and LocalSettings is
        // the one store on this platform that needs no file, no parse and no
        // failure path.
        void LoadHdrPreference();             // UI thread
        void SaveHdrPreference(bool on);      // UI thread
        void LoadMicPreference();             // UI thread
        // Smooth (display-synced) pacing; off = immediate. LocalSettings
        // "smoothPacing", absent = off. Applied live to the renderer.
        void LoadPacingPreference();          // UI thread
        // The About / Licenses screen, reached from Settings. UI thread.
        void ShowLicenses();
        void HideLicenses();
        // `licence` may be null for a file that is notice and licence in one.
        void ShowLicenseText(wchar_t const* notice, wchar_t const* licence);
        void ApplyMicLevel(uint32_t level);   // UI thread; both mic sliders end here
        /// Ask the console to switch transfer function, best-effort, and report
        /// what it actually did. BLOCKING — background thread only. Never
        /// changes `m_hdrEnabled`: a console that refuses is a console that
        /// will show a flatter picture, not a reason to renegotiate the stream.
        void ApplyHdrToDisplay(bool on, std::wstring const& when = {});   // background thread
        // The HDR request made the way moonlight makes it: with the swap chain
        // already presenting, declared PQ. UI thread on entry and on return;
        // the blocking request itself runs on a pool thread.
        Windows::Foundation::IAsyncAction RequestHdrWithLiveSwapChain(bool on, std::wstring when);
        // Stream start found HDR preferred but the output not in HDR: ask once
        // more with the swap chain live, then carry on into BeginStream.
        winrt::fire_and_forget RetryHdrThenStream();
        // Back to SDR once a stream that engaged HDR is over. UI thread.
        void RestoreSdrAfterStream(std::wstring const& why);
        void ShowDiagnostics();               // UI thread
        void HideDiagnostics();               // UI thread
        void EnterStreamingUi();              // UI thread
        void LeaveStreamingUi();              // UI thread

        // ── Keeping the console awake ──────────────────────────────────────
        //
        // Held for exactly as long as a stream is live. See the note on the
        // definition for why the console needs telling at all.
        void HoldDisplayAwake(bool on);       // UI thread
        void HookLifecycle();                 // UI thread, once

        // ── Two-step teardown ───────────────────────────────────────────────
        //
        // `DetachStream` walks away and lets the host hold its display for the
        // grace period; `ShowEndStream`/`HardEndSession` is the only path that
        // hands the monitor back. Keeping them apart is the whole feature — see
        // the notes in the .cpp.
        void DetachStream();                  // UI thread
        void ShowEndStream();                 // UI thread
        void HideEndStream();                 // UI thread
        Windows::Foundation::IAsyncAction HardEndSession();   // UI thread; finishes on a pool thread
        void RefreshHeldBadge();              // UI thread

        // The overlay is the ONLY chrome a running stream ever shows, and it
        // exists only while it is open. Opening it parks input forwarding, so
        // the controller drives the panel rather than the PC.
        void HookBackButton();                // UI thread, once
        void BuildOverlayChoices();           // UI thread, once
        void ShowOverlay();                   // UI thread
        void HideOverlay();                   // UI thread
        void RefreshOverlayState();           // UI thread
        void RefreshModeButtons();            // UI thread
        void ApplyStreamMode(uint32_t width, uint32_t height, uint32_t fps);

        // Stream quality: the mode and the bitrate bid, Echo Android's model.
        // A mode change snaps the bitrate to the mode's recommendation; the
        // slider then overrides it until the next mode change. Persisted in
        // LocalSettings as streamWidth/streamHeight/streamFps and, only while
        // overridden, bitrateKbps. See the note in the .cpp.
        void SelectStreamMode(uint32_t width, uint32_t height, uint32_t fps);   // UI thread
        void LoadStreamPreference();          // UI thread, once
        void SaveStreamPreference();          // UI thread
        void RefreshStreamQualityUi();        // UI thread
        uint32_t RecommendedBitrateKbps() const;
        uint32_t TargetBitrateKbps() const;   // what start_session asks for
        std::wstring DescribeStreamQuality() const;

        // Mouse mode is owned by the pad thread; these are the two ends of the
        // conversation with it. The button asks, the sink reports.
        void OnMouseModeChanged(bool on);     // any thread
        void ShowModeToast(bool on);          // UI thread

        // The centred, self-expiring banner. Anything that has to be seen from
        // three metres goes here rather than to the status line, which is small
        // text in a corner nobody is looking at. `accentKey` is an Ion brush
        // name — IonAmber for a refusal.
        void ShowToast(std::wstring const& text, wchar_t const* accentKey);  // UI thread

        // Builds whichever decoder `m_useFfmpeg` selects and wires it to the
        // renderer.
        std::wstring StartDecoder(uint32_t width, uint32_t height);

        void Append(hstring const& line);     // any thread
        void SetStatus(hstring const& text);  // any thread

        void OnSessionEvent(std::string const& json);
        void BeginStream();                   // UI thread
        void BeginPairing();                  // UI thread
        bool CanStream() const;               // UI thread
        bool CanPair() const;                 // UI thread

        // Wake-on-LAN. An OFFLINE card is a paired host from hosts.json that
        // mDNS cannot see; A on it sends the magic packet and watches for the
        // PC to reappear. See the note in the .cpp.
        bool SelectedHostOffline() const;     // UI thread
        std::wstring SavedMacFor(std::wstring const& address) const;
        void WakeSelectedHost();              // UI thread
        void SendWakePacket(std::wstring const& mac, std::wstring const& address);   // any thread; sends on a pool thread
        void OnWakeTick();                    // UI thread, 1 Hz while waking
        void OnWakeTargetAppeared();          // UI thread, from RefreshHostList
        void WakeAfterFailedConnect();        // UI thread

        std::wstring m_log;
        std::string  m_stateDir;

        // The `echo.json` escape hatch, read once at startup. Cached rather than
        // re-read: it is consulted by `CanStream`, which runs on every host-list
        // refresh, and a file read per mDNS TXT update is a lot of I/O to answer
        // a question whose answer cannot change while the app is running.
        std::string  m_configOverride;

        std::unique_ptr<echo::VideoRenderer> m_renderer;
        // Either implementation, behind one interface. Which one is running is
        // `m_useFfmpeg`, and the overlay can change it mid-session.
        std::unique_ptr<echo::VideoDecoder>  m_decoder;
        bool m_useFfmpeg = true;
        uint32_t m_backBufferWidth = 0;
        uint32_t m_backBufferHeight = 0;
        std::unique_ptr<echo::EchoSession>   m_session;
        std::unique_ptr<echo::HostDiscovery> m_discovery;
        // Whether the mDNS watcher has reported anything yet. Saved hosts are
        // drawn as OFFLINE cards the moment discovery starts, before the
        // network has said a word, so "no host awake" is only claimed once it
        // has (UI thread).
        bool m_discoveryAnswered = false;
        std::unique_ptr<echo::InputBridge>   m_input;

        std::vector<echo::DiscoveredHost> m_hosts;   // parallel to HostList items
        int  m_selected = -1;
        bool m_decoderReady = false;
        bool m_streaming = false;
        bool m_overlayOpen = false;
        bool m_diagnosticsOpen = false;
        bool m_appDrawerOpen = false;
        bool m_actionMenuOpen = false;
        bool m_settingsOpen = false;
        bool m_licensesOpen = false;
        bool m_smoothPacing = false;
        bool m_endStreamOpen = false;

        // ── A-gesture state ────────────────────────────────────────────────
        //
        // Both gestures are decided on the PRESS, and the press comes off the
        // PAD THREAD rather than from XAML — see OnPadAccept. Nothing waits for
        // a release.
        //
        // The counters are diagnostics, on the Diagnostics screen. `pad`
        // climbing while `xaml` stays at zero is the normal, expected reading
        // and it is the evidence for why this gesture is wired the way it is.
        // Having both on screen is what turns "the button is dead" into a
        // one-glance answer about WHICH path is dead.
        std::chrono::steady_clock::time_point m_lastTapAt{};
        uint32_t m_aPadEdges = 0;
        uint32_t m_aXamlEdges = 0;
        uint32_t m_aXamlUpEdges = 0;
        Windows::UI::Xaml::DispatcherTimer m_singleTapTimer{ nullptr };

        // Which app a stream launches. Virtual Desktop (5) by default: it is
        // the only one that gets this console its own monitor at the size we
        // asked for, and app 1 deliberately does not — see kQuickApps and kVirtualDesktopApp.
        uint32_t m_selectedApp = 5;

        // ── What the host may still be holding ─────────────────────────────
        //
        // Set when this client walks away from a live stream without telling
        // the host to stop. The host keeps the virtual display for its detach
        // grace period, and until somebody confirms End Stream that monitor is
        // still spoken for. The config is kept because `echo_release` needs one
        // and there is no session left to ask.
        bool m_hostHolding = false;
        std::string  m_heldConfig;
        std::wstring m_heldHostName;
        bool m_ending = false;                // an End Stream RPC is in flight

        // Microphone passthrough, 0-100; 0 = off. Persisted as `micLevel`.
        // See the note on OnMicLevelChanged.
        uint32_t m_micLevel = 0;

        // What the console is really putting on the wire to the TV, read back
        // from HdmiDisplayInformation rather than assumed from what we asked
        // for. Zero means we never got an answer (a PC, not a console).
        uint32_t m_outputWidth = 0;
        uint32_t m_outputHeight = 0;
        uint32_t m_outputHz = 0;

        // What the hardware says it can decode, read once at startup. Kept
        // because the diagnostics panel shows it — it is information now, not a
        // ceiling: see the note where the decode clamp used to be.
        echo::DecoderProbe m_probe;

        // What RequestBestHdmiMode reported, kept for the diagnostics screen.
        std::wstring m_hdmiNote;

        // ── The two HDR facts, and they are NOT the same fact ───────────────
        //
        // `m_hdrEnabled` is the USER'S PREFERENCE, loaded from LocalSettings
        // and defaulting to on. It is the only input to what the session asks
        // Nova to encode. Nothing the display API reports may override it.
        //
        // `m_hdrActive` is what the console said it was DOING after we asked
        // it to switch, read back from HdmiDisplayInformation. It is reporting
        // only - the diagnostics line and the startup log.
        //
        // These were one variable until 2026-09-23, and collapsing them is the
        // bug: a Series X enumerates its 119.88 Hz modes with
        // `IsSmpte2084Supported` clear while happily outputting 4K120 HDR10,
        // so the read-back vetoed a request the console would have honoured
        // and every session fell back to HEVC Main 8. moonlight-xbox keeps
        // them apart for the same reason - `enableHDR` decides the stream
        // format, `SetDisplayHDR` decides the panel, and neither consults the
        // other.
        //
        // The preference still does not reach the host unchecked: the session
        // request ANDs it with `VideoRenderer::CanPresentPq()` AND
        // `echo::ConsoleOutputIsHdr()` (AdvancedColorInfo, Kodi's check),
        // because PQ sent to a console whose output is SDR is shown
        // untone-mapped -- bleached or near-white, with no error anywhere. The
        // swap chain alone says yes even then (2026-10-07).
        bool m_hdrEnabled = true;
        bool m_hdrActive = false;
        // One HDR retry per stream start (see RetryHdrThenStream). UI thread.
        bool m_hdrRetried = false;
        // This stream put the console in HDR and owes it back to SDR when it
        // ends -- the dashboard is never shown in PQ. UI thread.
        bool m_hdrEngagedForStream = false;

        // What we ask the host to encode. Starts at the console's real output
        // size and is whatever the overlay last chose after that.
        uint32_t m_streamWidth = 1920;
        uint32_t m_streamHeight = 1080;
        uint32_t m_streamFps = 60;
        // True once a mode came from the user (Settings or the overlay), now or
        // in an earlier run. Until then the mode follows the TV's output.
        bool m_streamModeStored = false;
        // The slider's manual value in Kbps; 0 = follow the mode's
        // recommendation. Cleared by every mode change.
        uint32_t m_bitrateOverrideKbps = 0;
        // Set while code moves the slider, so the move is not read as a user
        // override. Starts TRUE: the XAML `Value` can raise ValueChanged inside
        // InitializeComponent, before LoadStreamPreference, and treating that
        // as a user move would overwrite the stored override with the default.
        // The first RefreshStreamQualityUi clears it.
        bool m_syncingBitrateSlider = true;

        // True while a pairing session is open, so the `paired` event knows to
        // hand straight off to a stream instead of just reporting success.
        bool m_pairing = false;

        // Revoked in the destructor: SystemNavigationManager is a per-view
        // singleton that outlives this page, and the handler captures `this`.
        event_token m_backToken{};

        // Built on first use. `m_displayHeld` is this side's half of the
        // DisplayRequest counter and is only ever 0 or 1: RequestRelease on a
        // count of zero throws, so every call goes through HoldDisplayAwake.
        Windows::System::Display::DisplayRequest m_displayRequest{ nullptr };
        bool m_displayHeld = false;
        // Application events, revoked in the destructor for the same reason as
        // m_backToken: the Application outlives the page.
        event_token m_suspendingToken{};
        event_token m_resumingToken{};

        // The stats line is built every tick whether or not the panel is
        // showing, so opening it can fill it immediately rather than leaving a
        // blank box until the next second ticks over.
        std::wstring m_statsLine;

        Windows::UI::Xaml::DispatcherTimer m_statsTimer{ nullptr };

        // The host being woken (empty = none), and the clock on it.
        std::wstring m_wakeAddress;
        std::wstring m_wakeName;
        std::wstring m_wakeMac;
        std::chrono::steady_clock::time_point m_wakeStarted{};
        bool m_wakeResent = false;
        Windows::UI::Xaml::DispatcherTimer m_wakeTimer{ nullptr };
        // The host the last stream attempt went to, so a connect that never
        // reached a grant can try waking it (a PC asleep behind a cached
        // mDNS record still reads ONLINE).
        std::wstring m_connectMac;
        std::wstring m_connectAddress;
        // Built on first use and restarted rather than replaced, so toggling
        // mouse mode twice quickly cannot have the first toast's expiry hide
        // the second one.
        Windows::UI::Xaml::DispatcherTimer m_toastTimer{ nullptr };

        // The drawer's accordion. Held so a second press mid-animation stops
        // the first one rather than fighting it — two storyboards driving the
        // same Height is how a panel ends up stuck at an arbitrary size.
        Windows::UI::Xaml::Media::Animation::Storyboard m_drawerStory{ nullptr };
    };
}

namespace winrt::EchoXbox::factory_implementation
{
    struct MainPage : MainPageT<MainPage, implementation::MainPage>
    {
    };
}
