# HomeLink

Connects the PCs on a home network: file transfer and remote control (in progress).

## Status

- Phase 1 (done): devices find each other on the LAN, pair once with a 6-digit code, and open an encrypted connection.
- Phase 2 (done): send files and folders of any size, with resume after an interruption.
- Phase 3 (done): view and control a paired PC's screen. Hardware H.264 encoding is picked automatically (NVIDIA, Intel, AMD), with a software fallback.
- Phase 4: unattended mode for a PC without a monitor. Phase 5: polish.

Both PCs must run the same version; a newer one cannot talk to an older one.

## Sending files

In the window, use "Send files..." or "Send folder..." on a paired PC, or drop files on the window.
Received files go to `Downloads\HomeLink` (changeable in the window).

From a script: `homelink --send <9-digit ID> <path>` sends and exits.

## Remote screen

"View screen" on a paired PC opens its screen in the window. While the window has the focus, the mouse
and every key (including the Windows key and Alt+Tab) go to the other PC; Ctrl+Alt+Del stays local.
Untick "Control mouse and keyboard" to only watch. The PC being viewed shows who is viewing and a Stop button.

- `homelink --view <9-digit ID>` opens straight into that PC's screen; add `--watch-only` to start without control.
- `homelink --no-remote-input` lets other PCs watch this one but not control it.
- `homelink --video-selftest` reports which encoder this PC uses and how fast it is.
- Set `HOMELINK_ENCODER=software` to skip the graphics card's encoder.

Limits for now: the primary monitor only, one viewer at a time, and no lock screen or UAC prompts (Phase 4).

## Build and run

    cargo build --release
    target\release\homelink.exe

Run the same exe on each PC. `homelink --help` lists the options (`--headless`, `--data-dir`, `--port`).

## Tests

    cargo test

## Going back to an earlier phase

Each finished phase has a tag: `git checkout phase-1-done`, `phase-2-done`, `phase-3-done`.

## Unattended PC (Phase 4, not yet confirmed on a second PC)

On a PC that will run without a monitor, pair it first using the window,
then run `install.bat` (it asks for administrator permission). That:

- copies the program to `C:\Program Files\HomeLink`
- adds a Windows service that starts with the PC and keeps a HomeLink
  "agent" running as SYSTEM in the session that owns the screen, so the
  sign-in screen, lock screen, permission prompts and administrator windows
  can be seen and controlled
- moves the PC's identity and pairings to `C:\ProgramData\HomeLink`
- opens the firewall for the program and turns off sleep on mains power

`uninstall.bat` undoes it and keeps the identity and pairings. Pairing needs
the window, so to pair another PC: uninstall, pair, install again.

Logs: `C:\ProgramData\HomeLink\logs` (`service.log`, `homelink.log`).

Without a monitor Windows usually offers only a small desktop and fast
capture is unavailable; HomeLink then falls back to a plain screen copy. A
dummy HDMI/DisplayPort plug gives a normal full-size, fast screen.

Wake-on-LAN: while a paired PC is online its network card address is noted;
when it is offline a "Wake up" button appears. The other PC's BIOS must
allow it (Wake on LAN on, Deep Sleep off) and Windows Fast Startup should
be off.

## Phase 5 (not yet confirmed on a second PC)

While viewing a screen:

- text copied on either PC can be pasted on the other (text only, up to 4 MB;
  from this PC it is sent while the viewer window is in front and controlling)
- "Quality" chooses Light, Normal or Sharpest video
- "Monitor" appears when the other PC has more than one monitor
- "Ctrl+Alt+Del" works when the other PC runs HomeLink as a service; the
  installer turns on Windows' "software secure attention" policy for services

Protocol version 4: every PC needs the new program.
