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
