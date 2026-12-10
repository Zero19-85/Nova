# Security Policy

Nova's host service (`nova-server.exe --service`) runs as **LocalSystem**,
starts helper processes with a SYSTEM token, injects keyboard, mouse and touch
input, and installs a display driver. A flaw in it can give an attacker full
control of the PC, so please report security problems **privately**, not in a
public issue.

## How to report

Use GitHub's private vulnerability reporting:

**<https://github.com/Zero19-85/Nova/security/advisories/new>**

(or the repository's **Security** tab → **Report a vulnerability**). Only you
and the maintainer can see the report.

Please include:

- what an attacker can do, and from where (same LAN, the internet, a local
  unprivileged account, a paired or unpaired client)
- the component: the host service, pairing (`47984`/`47989`), the Echo RPC
  (`48011`), the streaming ports, the signalling relay, the installer, or an
  Echo app
- steps to reproduce, or a proof of concept
- the Nova version or commit, the Windows version, and the client involved

Please do not test against machines you do not own, and do not publicly
disclose the issue until a fix is released or we have agreed on a date.

## What happens next

Nova is maintained by one person. You will get an acknowledgement as soon as
possible, then updates as the issue is confirmed and fixed. Fixes ship in a new
installer release (and, for the Echo apps, a store update), and the advisory is
published afterwards with credit to you, unless you prefer to stay anonymous.

## Supported versions

Only the latest release and the `main` branch receive security fixes.

## In scope

- Privilege escalation through the service, its named pipes
  (`\\.\pipe\NovaControl`, `NovaMedia`, `NovaInput`) or its helper processes
- Bypassing pairing: streaming, sending input, or reaching HTTPS endpoints
  without a paired client certificate
- Reaching the Echo RPC or the relay from outside its intended boundary, or
  forging a relay or mDNS answer that a client trusts
- Decrypting, replaying or injecting stream, input or microphone traffic
- Installer or uninstaller behaviour that a non-administrator can abuse

## Out of scope

- Anything that requires an attacker to already be an administrator on the PC
- Denial of service by flooding the LAN
- Vulnerabilities in third-party software Nova works with (Moonlight,
  ViGEmBus, VirtualHere, VB-Audio Virtual Cable, the Virtual Display Driver);
  please report those to their own projects
