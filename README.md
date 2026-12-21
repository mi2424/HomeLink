# HomeLink

Connects the PCs on a home network: file transfer and remote control (in progress).

## Status

- Phase 1 (done): devices find each other on the LAN, pair once with a 6-digit code, and open an encrypted connection.
- Phase 2: large file transfer. Phase 3: remote screen. Phase 4: unattended mode for a PC without a monitor. Phase 5: polish.

## Build and run

    cargo build --release
    target\release\homelink.exe

Run the same exe on each PC. `homelink --help` lists the options (`--headless`, `--data-dir`, `--port`).

## Tests

    cargo test

## Going back to an earlier phase

Each finished phase has a tag: `git checkout phase-1-done`.
