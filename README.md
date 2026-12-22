<h1 align="center">HomeLink</h1>

<p align="center">
  <b>Remote desktop and fast file transfer for the PCs in your own home.</b><br>
  No account, no cloud, no relay server: your PCs talk straight to each other over your own network.
</p>

<p align="center">
  <img alt="Windows 10 and 11" src="https://img.shields.io/badge/Windows-10%20%7C%2011-0078D6">
  <img alt="Written in Rust" src="https://img.shields.io/badge/built%20with-Rust-orange">
  <img alt="MIT license" src="https://img.shields.io/badge/license-MIT-green">
  <img alt="Version 1.1.0" src="https://img.shields.io/badge/version-1.1.0-4f8cff">
</p>

<p align="center">
  <img src="docs/screenshots/main-window.png" alt="The HomeLink main window: this PC's ID and pairing code, and a paired PC with View screen and Send files buttons" width="560">
</p>

## What it does

- **Remote screen and control.** See another PC's screen and use it with your mouse and keyboard. The video is H.264, encoded on the graphics card (NVIDIA, Intel Quick Sync or AMD, found automatically), with a software fallback.
- **Large file transfer.** Send files and whole folders of any size. A transfer that stops continues from where it stopped, and every file is checked after it arrives.
- **Get files from the other PC.** Look through the folders of a PC nobody is sitting at, tick what you want, and it is copied to you.
- **Finds your PCs by itself.** Every PC running HomeLink on the network appears in the list. No IP addresses to type.
- **Works on a PC with no monitor.** Installed as a service, a PC is reachable from the moment it is switched on, including its sign-in screen, lock screen and "Do you want to allow this app" prompts.
- **Wake-on-LAN.** Switch on a sleeping or powered-off PC from the list.
- **Copy and paste** text between the two PCs, choose the picture quality, pick a monitor, send Ctrl+Alt+Del.
- **Keeps itself up to date.** A new release is downloaded, checked against the project's signature and installed by itself, also on a PC without a monitor.
- **Private by design.** PCs are paired once with a 6-digit code. After that every connection is encrypted and only paired PCs are accepted.

<table>
<tr>
<td width="250" valign="top"><img src="docs/screenshots/viewer-menu.png" alt="The menu beside a remote screen: control, files, quality, monitor and video figures" width="230"></td>
<td valign="top">

### While viewing a screen

The menu at the left holds everything you need and folds away to a thin strip when you want the whole window for the picture.

| | |
|---|---|
| **Mouse and keyboard** | Untick to only watch |
| **Full screen** | The menu folds away by itself |
| **Ctrl + Alt + Del** | Needs HomeLink installed as a service on the other PC |
| **Send files / folder** | Or drop files anywhere on the window |
| **Get files from this PC** | Opens that PC's folders to copy files from |
| **Quality** | Light for a slow network, Sharp for the crispest text |
| **Monitor** | Appears when the other PC has more than one |

At the bottom: resolution, frames per second, network use, and which encoder the other PC is using.

</td>
</tr>
</table>

## Requirements

- Windows 10 or Windows 11, 64-bit, on every PC
- The PCs on the same home network. A network cable gives the best result; it was built and tested on cable, Wi-Fi much less
- Nothing else to install: HomeLink is one self-contained program

## Install

### 1. Download

Get the newest `HomeLink-x.y.z.zip` from the [latest release](../../releases/latest) and unzip it on each PC.

> Windows may show "Windows protected your PC" the first time, because the program is not signed with a paid certificate. Choose **More info**, then **Run anyway**.

### 2. Start it on both PCs

Double-click `homelink.exe`. If Windows Firewall asks, allow it on **Private networks**. Within a few seconds each PC shows the other in its list.

<details>
<summary>The other PC does not appear</summary>

- Both PCs must run the same HomeLink version. The version is shown next to the name at the top of the window, and beside each PC in the list. When another PC runs an incompatible version, HomeLink tells you.
- Run `allow-firewall.bat` on the PC that is missing from the list, and answer **Yes**. It opens the two ports HomeLink uses.
- Still nothing: type the other PC's IP address in "Add by IP".
- For anything else, run `diagnose.bat`. It writes `homelink-report.txt` with what it found.

</details>

### 3. Pair them (once)

On one PC click **Pair** next to the other PC, and type the 6-digit **pairing code** shown on that other PC. Each code works one time. From then on the two PCs trust each other.

### 4. Use it

- **View screen** opens the other PC's screen.
- **Send files** and **Send folder** copy to the other PC. Received files go to `Downloads\HomeLink` (change it at the bottom of the window).
- **Get files** opens the other PC's folders. Tick files or whole folders and press **Get selected**; they arrive in the same `Downloads\HomeLink` folder, with the usual progress, resume and checking.

<p align="center">
  <img src="docs/screenshots/get-files.png" alt="The Get files window: folders and files of the other PC with tick boxes and a Get selected button" width="520">
</p>

## Updates

HomeLink looks for a newer release when it starts and every half hour after that, and installs it by itself when nothing is running (no screen being viewed, no transfer). The window restarts in a few seconds and says "Updated to version ...". A PC that runs HomeLink as a service updates the same way with nobody present.

- Every release is signed with the project's release key. A copy of HomeLink only replaces itself with a file that carries this signature and is newer than itself; anything else is refused and the running version stays.
- **Check for updates** next to the version number asks right now.
- `homelink.exe --no-update` switches updating off for that run.
- Updating needs internet access; everything else in HomeLink does not.
- Version 1.0.0 cannot update itself. Install 1.1.0 or later once, by hand.

## A PC without a monitor

To reach a PC that runs unattended (a mini PC in a cupboard, a media PC), install HomeLink as a service on it:

1. Pair it first, using the window, while a monitor is still attached.
2. Close the window and run `install.bat`. Answer **Yes** when Windows asks for administrator permission.

From now on HomeLink starts with Windows, before anyone signs in. The PC keeps its ID and its pairings.

What `install.bat` does:

| | |
|---|---|
| Program | Copied to `C:\Program Files\HomeLink` |
| Service | "HomeLink", starts automatically, restarts if it ever fails |
| Firewall | One rule allowing the program |
| Sleep | Turned off on mains power, so the PC stays reachable |
| Ctrl+Alt+Del | Windows' "software secure attention" policy is enabled for services |

`uninstall.bat` removes all of it again and keeps the ID and pairings.

Good to know:

- While the service runs there is no window on that PC. To pair another PC or rename it: `uninstall.bat`, use the window, `install.bat` again.
- It updates itself (see [Updates](#updates)). To update by hand, run the new version's `install.bat`; it replaces the old one.
- Files sent to that PC are saved in `C:\Users\Public\Downloads\HomeLink`.
- **No monitor plugged in at all?** Windows then offers only a small, slow screen. A "dummy" HDMI or DisplayPort plug (a few dollars) gives a normal full-size, fast one.

### Switching the PC on from another room

For "Wake up" to work, set these once on the PC that should wake:

- In the BIOS: **Wake on LAN** on, **Deep Sleep** off. For a PC that should come back after a power cut: **AC Recovery → Power On**.
- In Windows: turn off **Fast Startup** (Control Panel → Power Options → Choose what the power buttons do).
- It must be on a network cable, not Wi-Fi.

HomeLink notes the PC's network card address while it is online. When it is offline, a **Wake up** button appears next to it.

## How it works

```
 PC being used                                    PC being shown
┌──────────────────────┐                        ┌──────────────────────────┐
│ window  ◄── decode ◄─┼──── H.264 video ───────┼─ encode ◄── screen capture│
│ mouse, keyboard ─────┼──── input, clipboard ──┼─► replayed on that PC     │
│ files ───────────────┼──── file data ─────────┼─► Downloads\HomeLink      │
└──────────────────────┘   one encrypted link   └──────────────────────────┘
        ▲  every 2 seconds: "I am here" on the local network  ▲
```

- **Discovery:** a small broadcast on UDP port 47800. It carries a name and an ID, nothing secret.
- **Connections:** TCP port 47801, encrypted with the [Noise protocol](https://noiseprotocol.org/) (XX pattern, X25519, ChaCha20-Poly1305).
- **Pairing:** the 6-digit code is used in a password-authenticated key exchange (SPAKE2), so someone listening on the network cannot learn it or guess it offline. Pairing stores the other PC's public key; later connections are accepted only from stored keys.
- **Screen:** Desktop Duplication captures the screen only when it changes; Media Foundation encodes it. When the network or the viewer falls behind, frames are skipped instead of queued, so delay does not build up.
- **Files:** sent in order over their own encrypted connection, resumed from the bytes already received, verified with BLAKE3.

## Security

- HomeLink is made for a **trusted home network**. It does not work across the internet and does not try to.
- Only paired PCs can connect. A PC installed as a service does not accept new pairings at all.
- A paired PC can read any file of the other PC ("Get files"), just as it can see and control its screen.
- Updates come from this repository's releases and must be signed with the release key, whose private half is not in the repository.
- One PC views a screen at a time, and a PC with a window shows who is viewing, with a **Stop** button.
- The service runs as the Windows SYSTEM account. That is what lets it show the sign-in screen, and it means a paired PC has full control of that PC. Pair only PCs you own.
- Found a security problem? Please open an issue.

## Limits

- Windows only.
- Copy and paste carries text, not files or pictures.
- Decoding on the viewing PC uses the processor; very large screens (above 1440p) may show fewer frames per second there.
- Sound is not carried.

## Building from source

You need [Rust](https://rustup.rs/) with the MSVC toolchain (Visual Studio Build Tools, "Desktop development with C++").

```
cargo build --release
```

The program is `target\release\homelink.exe`. `cargo test` runs the tests; some of them share the real screen between two in-process devices.

| Crate | Purpose |
|---|---|
| `homelink-core` | Discovery, pairing, encrypted connections, file transfer, screen session |
| `homelink-screen` | Screen capture, video encode and decode, input, clipboard |
| `homelink-app` | The window, the service and the installer |

Useful switches: `homelink --help`, `homelink --version`, `homelink --video-selftest` (which encoder this PC uses, and how fast).

### Making a release

`tools\release.ps1` builds, tests, signs and packs a release; with `-Publish` it pushes the tag and creates the GitHub release, and installed copies pick it up within half an hour. It needs the release key file. A fork that wants its own updates makes its own key with `homelink --new-release-key <file>` and puts the printed public key and its own release address into `crates/homelink-app/src/update.rs`.

## License

[MIT](LICENSE)
