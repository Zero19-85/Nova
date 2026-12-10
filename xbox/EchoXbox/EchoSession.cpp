#include "pch.h"
#include "EchoSession.h"
#include "EchoBridge.h"
#include "VideoDecoder.h"
#include "GameAudio.h"
#include "MicCapture.h"
#include "HostDiscovery.h"

#include <winrt/Windows.Data.Json.h>

#include <fstream>
#include <sstream>
#include <array>

using namespace winrt;
using namespace Windows::Data::Json;

namespace echo {
namespace {

// A 4K IDR under Nova's rate control is well under a megabyte, but a frame is
// not required to be — so the feeder grows on FILL_TOO_SMALL rather than
// assuming.
constexpr int32_t kInitialFrameBuffer = 2 * 1024 * 1024;
constexpr int32_t kMaxFrameBuffer     = 32 * 1024 * 1024;

std::string HostsPath(std::string const& dir) { return dir + "\\hosts.json"; }

std::string ReadFile(std::string const& path) {
    std::ifstream in(path, std::ios::binary);
    if (!in) return {};
    std::ostringstream ss;
    ss << in.rdbuf();
    return ss.str();
}

// JSON string escaping. Only ever applied to values we control (paths,
// addresses, fingerprints), but a Windows path is full of backslashes and an
// unescaped one silently corrupts the config the bridge then rejects for a
// reason that names the wrong field.
std::string Escape(std::string const& value) {
    std::string out;
    out.reserve(value.size() + 8);
    for (char c : value) {
        switch (c) {
            case '\\': out += "\\\\"; break;
            case '"':  out += "\\\""; break;
            case '\n': out += "\\n";  break;
            case '\r': out += "\\r";  break;
            case '\t': out += "\\t";  break;
            default:   out += c;      break;
        }
    }
    return out;
}

std::string Narrow(std::wstring const& value) { return to_string(hstring(value)); }

}  // namespace

std::string JsonField(std::string const& json, char const* key) noexcept {
    // Deliberately a scanner and not a parser: this reads events produced by
    // our own bridge, it only needs flat string/number fields, and 20
    // dependency-free lines cannot throw on a shape it did not expect.
    try {
        const std::string needle = std::string("\"") + key + "\"";
        auto pos = json.find(needle);
        if (pos == std::string::npos) return {};
        pos = json.find(':', pos + needle.size());
        if (pos == std::string::npos) return {};
        ++pos;
        while (pos < json.size() && (json[pos] == ' ' || json[pos] == '\t')) ++pos;
        if (pos >= json.size()) return {};

        if (json[pos] == '"') {
            ++pos;
            std::string out;
            while (pos < json.size() && json[pos] != '"') {
                if (json[pos] == '\\' && pos + 1 < json.size()) ++pos;
                out.push_back(json[pos++]);
            }
            return out;
        }
        const auto start = pos;
        while (pos < json.size() && json[pos] != ',' && json[pos] != '}') ++pos;
        auto out = json.substr(start, pos - start);
        while (!out.empty() && (out.back() == ' ' || out.back() == '\n' || out.back() == '\r')) {
            out.pop_back();
        }
        return out;
    } catch (...) {
        return {};
    }
}

// ── The paired-host store ───────────────────────────────────────────────────

std::string LoadHostFingerprint(std::string const& stateDir,
                                std::wstring const& address) noexcept {
    try {
        const auto raw = ReadFile(HostsPath(stateDir));
        if (raw.empty()) return {};
        JsonObject root{ nullptr };
        if (!JsonObject::TryParse(to_hstring(raw), root)) return {};
        const hstring key{ address };
        if (!root.HasKey(key)) return {};
        auto entry = root.GetNamedObject(key);
        return to_string(entry.GetNamedString(L"fingerprint", L""));
    } catch (...) {
        return {};
    }
}

void SaveHostFingerprint(std::string const& stateDir, std::wstring const& address,
                         std::wstring const& name, std::string const& fingerprint) noexcept {
    try {
        if (address.empty() || fingerprint.empty()) return;

        JsonObject root{ nullptr };
        const auto raw = ReadFile(HostsPath(stateDir));
        if (raw.empty() || !JsonObject::TryParse(to_hstring(raw), root)) {
            root = JsonObject();
        }

        // Updated in place, not rebuilt: a re-pair must not throw away the
        // wake MAC learned while the host was awake.
        JsonObject entry;
        if (root.HasKey(hstring(address))) entry = root.GetNamedObject(hstring(address));
        entry.SetNamedValue(L"name", JsonValue::CreateStringValue(hstring(name)));
        entry.SetNamedValue(L"fingerprint",
                            JsonValue::CreateStringValue(to_hstring(fingerprint)));
        root.SetNamedValue(hstring(address), entry);

        const auto text = to_string(root.Stringify());
        std::ofstream out(HostsPath(stateDir), std::ios::binary | std::ios::trunc);
        if (out) out.write(text.data(), static_cast<std::streamsize>(text.size()));
    } catch (...) {
        // A failure here costs one re-pair, never a broken session.
    }
}

std::vector<SavedHost> LoadSavedHosts(std::string const& stateDir) noexcept {
    std::vector<SavedHost> out;
    try {
        const auto raw = ReadFile(HostsPath(stateDir));
        if (raw.empty()) return out;
        JsonObject root{ nullptr };
        if (!JsonObject::TryParse(to_hstring(raw), root)) return out;
        for (auto const& pair : root) {
            if (pair.Value().ValueType() != JsonValueType::Object) continue;
            auto entry = pair.Value().GetObject();
            SavedHost host;
            host.address = std::wstring(pair.Key());
            host.name = std::wstring(entry.GetNamedString(L"name", L""));
            host.fingerprint = to_string(entry.GetNamedString(L"fingerprint", L""));
            host.mac = std::wstring(entry.GetNamedString(L"mac", L""));
            if (!host.fingerprint.empty()) out.push_back(std::move(host));
        }
    } catch (...) {
    }
    return out;
}

void SaveHostMac(std::string const& stateDir, std::wstring const& address,
                 std::wstring const& mac) noexcept {
    try {
        if (address.empty() || mac.empty()) return;
        JsonObject root{ nullptr };
        const auto raw = ReadFile(HostsPath(stateDir));
        if (raw.empty() || !JsonObject::TryParse(to_hstring(raw), root)) return;
        // Paired hosts only: an unpaired advertisement has no card to wake.
        if (!root.HasKey(hstring(address))) return;
        auto entry = root.GetNamedObject(hstring(address));
        if (entry.GetNamedString(L"mac", L"") == mac) return;   // the common case: no write
        entry.SetNamedValue(L"mac", JsonValue::CreateStringValue(hstring(mac)));
        root.SetNamedValue(hstring(address), entry);
        const auto text = to_string(root.Stringify());
        std::ofstream out(HostsPath(stateDir), std::ios::binary | std::ios::trunc);
        if (out) out.write(text.data(), static_cast<std::streamsize>(text.size()));
    } catch (...) {
        // Costs the wake MAC until the next sighting, never a session.
    }
}

// ── Config assembly ─────────────────────────────────────────────────────────

std::string BuildPairConfig(std::string const& identityDir,
                            DiscoveredHost const& host) noexcept {
    // Pairing needs only the host's address: the handshake carries its own
    // mutual proof, which is exactly why it can run over Nova's
    // unauthenticated HTTP port.
    std::string json = "{";
    json += "\"identity_dir\":\"" + Escape(identityDir) + "\",";
    json += "\"host\":\"" + Escape(Narrow(host.address)) + "\",";
    json += "\"device_name\":\"Xbox\",";
    json += "\"consent_secs\":180";
    json += "}";
    return json;
}

std::string BuildConnectConfig(std::string const& identityDir,
                               DiscoveredHost const& host,
                               std::string const& hostFingerprint,
                               std::string const& res, uint32_t fps,
                               uint32_t bitrateKbps, uint32_t appId,
                               bool hdr) noexcept {
    std::string json = "{";
    json += "\"identity_dir\":\"" + Escape(identityDir) + "\",";
    json += "\"relay_url\":\"" + Escape(Narrow(host.relayUrl)) + "\",";
    json += "\"relay_pin\":\"" + Escape(Narrow(host.relayPin)) + "\",";
    // From the PIN handshake, never from the mDNS `fp`. See EchoSession.h.
    json += "\"host_fingerprint\":\"" + Escape(hostFingerprint) + "\",";
    json += "\"res\":\"" + Escape(res) + "\",";
    json += "\"fps\":" + std::to_string(fps) + ",";
    json += "\"codec\":\"hevc\",";
    // The user's HDR10 preference, gated by the caller on the swap chain
    // accepting BT.2020 PQ AND the console's output really being HDR
    // (`echo::ConsoleOutputIsHdr`, AdvancedColorInfo) -- never on the HDMI
    // mode's IsSmpte2084Supported flag alone, for the reason below.
    //
    // It used to be the read-back from `HdmiDisplayInformation` -- "the console
    // says it is in PQ" -- and that was wrong twice over. A Series X reports
    // `IsSmpte2084Supported` clear on its 119.88 Hz modes while outputting
    // 4K120 HDR10, so the probe said SDR on hardware that was already in HDR;
    // and the probe is answering a question about the PANEL when the field is a
    // question about the STREAM. moonlight-xbox sets
    // `VIDEO_FORMAT_H265_MAIN10` straight from its `enableHDR` setting with no
    // display call anywhere near it (State/MoonlightClient.cpp:267), which is
    // why it gets HDR10 on the same TV.
    //
    // What the client still owes when this is true: the renderer converts
    // full-range PQ itself (shader CSC) and declares
    // DXGI_COLOR_SPACE_RGB_FULL_G2084_NONE_P2020 on the swap chain. The host
    // answers Main10 at FULL range, so a client that asks for HDR without both
    // halves in place gets a washed-out picture and no error anywhere.
    json += std::string("\"hdr\":") + (hdr ? "true," : "false,");
    json += "\"bitrate_kbps\":" + std::to_string(bitrateKbps) + ",";
    // App 5 ("Virtual Desktop") is the HEADLESS one, and this single field is
    // what decides whether the console gets its own monitor or a mirror of the
    // PC's. `app_launcher::uses_virtual_display` early-returns false for app 1
    // (Desktop) before it ever consults `headless_for_all_apps`, so a Desktop
    // session always mirrors the physical display at the physical display's
    // size. App 5 launches no process; it exists precisely to mean "a desktop,
    // on a virtual monitor, at the size the client asked for".
    json += "\"app_id\":" + std::to_string(appId) + ",";
    // The LAN endpoint we observed ourselves, so the cascade tries the direct
    // path first and only falls back to the relay if it does not answer. The
    // host's Echo RPC port is fixed at 48011.
    if (!host.address.empty()) {
        json += "\"lan_endpoint\":\"" + Escape(Narrow(host.address)) + ":48011\",";
    }
    json += "\"punch_secs\":8";
    json += "}";
    return json;
}

std::string LoadConfigOverride(std::string const& stateDir) noexcept {
    try {
        return ReadFile(stateDir + "\\echo.json");
    } catch (...) {
        return {};
    }
}

// ── Session ─────────────────────────────────────────────────────────────────

EchoSession::~EchoSession() { Close(); }

bool EchoSession::Pair(std::string const& configJson, EventSink sink,
                       std::wstring& error) noexcept {
    if (m_handle) { error = L"a session is already open"; return false; }

    m_handle = echo_pair(configJson.c_str());
    if (m_handle == 0) {
        std::array<char, 1024> reason{};
        echo_last_error(reason.data(), static_cast<int32_t>(reason.size()));
        error = L"pair refused: " + std::wstring(to_hstring(reason.data()));
        return false;
    }
    m_running.store(true, std::memory_order_release);
    m_pump = std::thread([this, sink] { PumpEvents(sink); });
    return true;
}

bool EchoSession::Connect(std::string const& configJson, EventSink sink,
                          VideoDecoder* decoder, std::wstring& error) noexcept {
    if (m_handle) { error = L"a session is already open"; return false; }

    m_handle = echo_connect(configJson.c_str());
    if (m_handle == 0) {
        std::array<char, 1024> reason{};
        echo_last_error(reason.data(), static_cast<int32_t>(reason.size()));
        error = L"connect refused: " + std::wstring(to_hstring(reason.data()));
        return false;
    }
    m_running.store(true, std::memory_order_release);
    m_pump = std::thread([this, sink] { PumpEvents(sink); });
    m_feed = std::thread([this, decoder] { FeedFrames(decoder); });
    m_audio = std::thread([this] { RenderAudio(); });
    return true;
}

// ── Downstream audio ────────────────────────────────────────────────────────
//
// Pull model, on the console's audio clock: keep a few 20 ms buffers queued in
// the XAudio2 voice and, each time the device finishes one, take one step from
// the bridge's jitter buffer. See GameAudio.h for why this is the whole design.
void EchoSession::RenderAudio() noexcept {
    // 60 ms ahead of the device. Enough to ride out a late wake on a busy
    // console without the device ever running dry; small next to the jitter
    // buffer upstream, which is where the real latency budget lives.
    constexpr uint32_t kQueuedBuffers = 3;

    m_audioDecoded = m_audioSilent = m_audioErrors = 0;
    GameAudio audio;
    std::wstring error;
    if (!audio.Open(error)) {
        std::lock_guard<std::mutex> lk(m_audioMutex);
        m_audioState = L"OFF - " + error;
        return;
    }
    {
        std::lock_guard<std::mutex> lk(m_audioMutex);
        m_audioState = L"playing (Opus 48 kHz stereo -> XAudio2)";
    }

    std::vector<uint8_t> packet(4000);
    int64_t meta = 0;
    while (m_running.load(std::memory_order_acquire)) {
        while (m_running.load(std::memory_order_acquire) && audio.Queued() < kQueuedBuffers) {
            // Re-read every step: Close zeroes it before closing, and the
            // bridge answers 0 with AUDIO_BAD_HANDLE -- the same contract the
            // frame feeder relies on.
            const int32_t code = echo_poll_audio(m_handle, packet.data(),
                                                 static_cast<int32_t>(packet.size()), &meta);
            if (code == AUDIO_PACKET) {
                if (!audio.SubmitPacket(packet.data(), static_cast<size_t>(meta))) {
                    audio.SubmitSilence();   // keep the clock running past a bad packet
                }
            } else if (code == AUDIO_CONCEAL || code == AUDIO_SILENCE) {
                audio.SubmitSilence();
            } else if (code == AUDIO_TOO_SMALL) {
                if (meta <= 0 || meta > 64 * 1024) break;
                packet.resize(static_cast<size_t>(meta));
            } else if (code == AUDIO_IDLE) {
                break;   // nothing expected; let the voice drain and look again
            } else {
                // AUDIO_BAD_HANDLE: the session is over.
                m_audioDecoded = audio.Decoded();
                m_audioSilent = audio.Silent();
                m_audioErrors = audio.DecodeErrors();
                std::lock_guard<std::mutex> lk(m_audioMutex);
                m_audioState = L"stopped (session ended)";
                return;
            }
        }
        m_audioDecoded = audio.Decoded();
        m_audioSilent = audio.Silent();
        m_audioErrors = audio.DecodeErrors();
        audio.WaitForBufferEnd(20);
    }
    std::lock_guard<std::mutex> lk(m_audioMutex);
    m_audioState = L"stopped";
}

std::wstring EchoSession::AudioReport() const {
    std::wstring state;
    {
        std::lock_guard<std::mutex> lk(m_audioMutex);
        state = m_audioState;
    }
    wchar_t counts[160]{};
    swprintf_s(counts, L"  ::  %llu decoded, %llu silent, %llu decode errors",
               static_cast<unsigned long long>(m_audioDecoded.load()),
               static_cast<unsigned long long>(m_audioSilent.load()),
               static_cast<unsigned long long>(m_audioErrors.load()));
    return state + counts;
}

// ── Upstream microphone ─────────────────────────────────────────────────────

void EchoSession::SetMicLevel(uint32_t level) noexcept {
    std::shared_ptr<MicCapture> released;
    {
        std::lock_guard<std::mutex> lk(m_micMutex);
        if (level == 0 || !m_handle) {
            // Released, not paused: a muted microphone should not hold the
            // headset, the same rule Android's MicCapture.stop() states.
            released = std::move(m_mic);
        } else if (m_mic) {
            m_mic->SetLevel(level);
        } else {
            m_mic = MicCapture::Start(m_handle, level);
        }
    }
    if (released) released->Stop();
}

void EchoSession::StopMic() noexcept {
    std::shared_ptr<MicCapture> mic;
    {
        std::lock_guard<std::mutex> lk(m_micMutex);
        mic = std::move(m_mic);
    }
    if (mic) mic->Stop();
}

std::wstring EchoSession::MicReport() const {
    std::lock_guard<std::mutex> lk(m_micMutex);
    return m_mic ? m_mic->Report() : std::wstring(L"off (level 0, or no stream)");
}

void EchoSession::PumpEvents(EventSink sink) noexcept {
    std::array<char, 4096> buffer{};
    while (m_running.load(std::memory_order_acquire)) {
        const int32_t code = echo_poll_event(m_handle, 250, buffer.data(),
                                             static_cast<int32_t>(buffer.size()));
        if (code == ECHO_BAD_HANDLE) break;   // the session ended
        if (code > 0 && sink) {
            sink(std::string(buffer.data(), static_cast<size_t>(code)));
        }
        // ECHO_OK means the timeout expired with nothing to report, which is
        // the normal state of a healthy session.
    }
}

void EchoSession::FeedFrames(VideoDecoder* decoder) noexcept {
    std::vector<uint8_t> buffer(kInitialFrameBuffer);
    int64_t meta[3]{};

    // The first frame of a session, and the first after any gap, must tell the
    // decoder its reference chain restarts here. `echo-client`'s keyframe gate
    // guarantees the first frame we ever see is an IDR.
    bool discontinuity = true;

    // Decode-failure repair state — see the block at the bottom of the loop.
    uint64_t lastErrors = 0;
    auto lastIdrRequest = std::chrono::steady_clock::now() - std::chrono::seconds(10);

    while (m_running.load(std::memory_order_acquire)) {
        const int32_t got = echo_fill_buffer(
            m_handle, buffer.data(), static_cast<int32_t>(buffer.size()), meta, 100);

        if (got == FILL_TIMEOUT) continue;
        if (got == FILL_ENDED || got == FILL_BAD_HANDLE) break;

        if (got == FILL_TOO_SMALL) {
            const auto needed = static_cast<size_t>(meta[0]);
            if (needed > static_cast<size_t>(kMaxFrameBuffer)) break;
            buffer.resize(needed);
            discontinuity = true;   // that frame is gone; the chain has a hole
            continue;
        }
        if (got <= 0) continue;

        const bool keyframe = (meta[1] & 1) != 0;
        if (decoder && !decoder->Submit(buffer.data(), static_cast<uint32_t>(got),
                                        keyframe, discontinuity, meta[2])) {
            discontinuity = true;
            continue;
        }
        discontinuity = false;
        m_framesFed.fetch_add(1, std::memory_order_relaxed);
        // Wake the present loop: the picture is decoded (see
        // VideoDecoder::OutputReadyAfterSubmit). A no-op unless installed.
        if (decoder) decoder->NotifySubmitted();

        // ── A decode error has to reach the host, or it is permanent ────────
        //
        // `echo-client` has two keyframe gates and both work, but they guard
        // what ARRIVES: the session's first frame, and frames after a queue
        // drop. Neither can see a frame that arrived intact and then failed to
        // DECODE — a surface the decoder could not obtain, a reference it no
        // longer holds. Nothing upstream knows anything went wrong.
        //
        // On a moving picture that heals itself as blocks get intra-coded. On
        // a STATIC desktop it does not, and that is the case that produced a
        // grey screen with a mouse trail cut through it: the host had dropped
        // to the 5 fps keep-alive, was sending duplicate P-frames, and the only
        // regions ever repainted were the ones the cursor moved over. Measured
        // live on 2026-09-08 — 72 invalidations early in the session, ZERO for
        // the several minutes it then sat broken. Nothing was going to fix it.
        //
        // So: ask. Rate-limited to one request every two seconds, because the
        // opposite failure is on record too — the Android MediaCodec wedge sent
        // 198 keyframe requests in 59 seconds and buried the host.
        if (decoder) {
            const uint64_t errors = decoder->DecodeErrors();
            if (errors != lastErrors) {
                lastErrors = errors;
                const auto now = std::chrono::steady_clock::now();
                if (now - lastIdrRequest > std::chrono::seconds(2)) {
                    lastIdrRequest = now;
                    echo_request_idr(m_handle);
                    m_idrRequests.fetch_add(1, std::memory_order_relaxed);
                }
            }
        }
    }
}

// ── Uplink ──────────────────────────────────────────────────────────────────
//
// `m_handle` is read without a lock, deliberately. `Close` zeroes it before it
// calls `echo_close`, so the worst a racing input thread can do is pass a
// handle that has just been closed — and the bridge answers that with `false`
// rather than faulting. That guarantee is what makes a lock unnecessary on a
// path that runs 250 times a second.

bool EchoSession::SendInput(int32_t kind, int32_t a, int32_t b, int32_t c,
                            int32_t d) noexcept {
    const uint64_t handle = m_handle;
    return handle != 0 && echo_send_input(handle, kind, a, b, c, d);
}

bool EchoSession::SendGamepad(int32_t slot, int32_t activeMask, int32_t buttons,
                              int32_t leftTrigger, int32_t rightTrigger,
                              int32_t leftX, int32_t leftY,
                              int32_t rightX, int32_t rightY) noexcept {
    const uint64_t handle = m_handle;
    return handle != 0 &&
           echo_send_gamepad(handle, slot, activeMask, buttons, leftTrigger,
                             rightTrigger, leftX, leftY, rightX, rightY);
}

bool EchoSession::PollRumble(int32_t slot, uint16_t& low, uint16_t& high) const noexcept {
    low = high = 0;
    // Same unlocked read as the uplink above, and safe for the same reason:
    // the bridge answers a just-closed handle with "stopped", never a fault.
    const uint64_t handle = m_handle;
    return handle != 0 && echo_poll_rumble(handle, slot, &low, &high) == RUMBLE_ON;
}

bool EchoSession::SetDisplay(uint32_t width, uint32_t height,
                             uint32_t refreshHz) noexcept {
    const uint64_t handle = m_handle;
    // HDR is not flipped from here: the encoder's dynamic range is fixed for a
    // session's life, and the Worker says so rather than pretending otherwise.
    return handle != 0 && echo_set_display(handle, width, height, refreshHz, false);
}

std::string EchoSession::Stats() const noexcept {
    if (!m_handle) return {};
    std::array<char, 2048> buffer{};
    const int32_t code = echo_stats(m_handle, buffer.data(), static_cast<int32_t>(buffer.size()));
    if (code <= 0) return {};
    return std::string(buffer.data(), static_cast<size_t>(code));
}

void EchoSession::Close() noexcept {
    m_running.store(false, std::memory_order_release);

    // Close the handle FIRST: it wakes both threads out of their blocking
    // waits, because `echo_poll_event` and `echo_fill_buffer` each answer their
    // own "not a session" code rather than faulting — which is exactly what the
    // bridge guarantees for a handle torn down underneath a caller.
    const uint64_t handle = m_handle;
    {
        // Under the mic lock, so a SetMicLevel racing this cannot open a new
        // microphone on a handle about to be freed.
        std::lock_guard<std::mutex> lk(m_micMutex);
        m_handle = 0;
    }
    StopMic();   // before echo_close: see StopMic
    if (handle) echo_close(handle);

    if (m_feed.joinable()) m_feed.join();
    if (m_audio.joinable()) m_audio.join();
    if (m_pump.joinable()) m_pump.join();
}

void EchoSession::Detach() noexcept {
    m_running.store(false, std::memory_order_release);

    // Identical shape to Close, with one different bridge call. `echo_detach`
    // suppresses the goodbye rather than merely skipping the wait for it, so
    // nothing here has to race anything: by the time this returns the host has
    // been told nothing at all, and it reaches its own detach path when the
    // tunnel goes quiet.
    const uint64_t handle = m_handle;
    {
        std::lock_guard<std::mutex> lk(m_micMutex);
        m_handle = 0;
    }
    StopMic();   // before echo_detach: see StopMic
    if (handle) echo_detach(handle);

    if (m_feed.joinable()) m_feed.join();
    if (m_audio.joinable()) m_audio.join();
    if (m_pump.joinable()) m_pump.join();
}

}  // namespace echo
