# Privacy Policy — Nova and Echo

*Effective 10 December 2026*

Nova is a game-streaming host you install on your own PC. Echo is its client
app for Xbox and Android. This policy covers both.

## The short version

- **We collect nothing.** Nova and Echo have no accounts, no analytics, no
  advertising, no telemetry and no crash reporting to us. We do not run any
  server that your data passes through.
- **Your stream goes directly between your own devices**, encrypted, over your
  home network or, when you are away, over the internet.
- **Everything Nova and Echo store stays on your devices.**

## What travels between your devices

When you stream, Echo and your PC exchange, directly with each other:

- **Video and game audio** from your PC to Echo
- **Controller, keyboard, mouse and touch input** from Echo to your PC
- **Microphone audio** from Echo to your PC, only while a stream is running
  and only if you have allowed microphone access. You can turn it off in
  Echo's settings. It is played into a virtual microphone on your PC, for the
  apps you use there; Nova does not record or store it.
- **Controller vibration** from your PC back to Echo

Echo encrypts this traffic with keys from the pairing you complete with a PIN.
Nobody else, including us, receives a copy.

## Network services Nova and Echo contact

To connect your devices, a few things are sent outside them:

| What | Who receives it | Why |
|---|---|---|
| A small address request (no stream content) | Public STUN servers run by Google (`stun.l.google.com`) and Cloudflare (`stun.cloudflare.com`) | To learn your network's public address so a stream can reach you away from home. Like any internet request, it shows them your IP address. |
| Connection addresses | The signalling relay, which the Nova installer sets up **on your own PC** | Lets Echo find your PC over the internet. Only addresses pass through it, never your stream. |
| A port-forwarding request | Your own router (UPnP) | Opens the ports a remote stream needs. |
| Your PC's name, network address, certificate fingerprint, network adapter address (for Wake-on-LAN) and, if set up, the relay's address | Devices on your local network (mDNS) | Lets Echo and Moonlight find, wake and reach your PC. |

If ViGEmBus (the virtual controller driver) is missing, Nova offers to download
its official installer from GitHub. It downloads only if you agree.

## What is stored, and where

**On your PC (Nova):** the paired devices' names and certificates, your
settings, log files, and recordings you choose to make. Logs include device
names and network addresses, for troubleshooting. Nothing is uploaded.

**On your Xbox or phone (Echo):** the hosts you have paired with, Echo's own
pairing certificate, and your settings. Nothing is uploaded.

Uninstalling Echo removes everything it stored. Un-pairing a device in Nova
removes that device's entry. Uninstalling Nova leaves its settings, pairings,
logs and relay identity in its install folder (by default
`C:\Program Files\Nova Server`), so a reinstall keeps your paired devices;
delete that folder to remove them.

## Bug reports

Nova's tray menu can prepare a bug report. It saves a zip file to your Desktop
and opens a GitHub issue form in your browser. **Nothing is sent
automatically.** The zip contains logs (with some details removed), hardware
information and a picture of the screen; you decide whether to attach it, and
it is then public on GitHub under your own account.

## App stores and operating systems

Microsoft (Microsoft Store, Xbox, Windows) and Google (Android) may collect
information about app installs, crashes and usage under their own privacy
policies. We do not receive or control that data.

## Children

Nova and Echo do not collect personal information from anyone, including
children.

## Changes and contact

If this policy changes, the new version will be published at this address and
in the project repository, with a new effective date.

Questions: open an issue at <https://github.com/Zero19-85/Nova/issues> or use
the contact details at <https://origin1985.com>.
