# Changelog

The version is shown at the top of the HomeLink window, beside each PC in the
list, and by `homelink --version`. PCs must run compatible versions to see
each other; HomeLink says so when they do not.

## 1.1.0

- **Get files:** look through the folders of a paired PC and copy files and
  folders from it, from the list or from the menu beside a remote screen
- **Automatic updates:** new releases are downloaded, checked against the
  project's signature and installed by themselves, also in service mode;
  "Check for updates" asks right now, `--no-update` switches it off
- Works with 1.0.0 on the other PC for everything except "Get files"

## 1.0.0

First public version.

- Remote screen with mouse and keyboard control; hardware video encoding
  (NVIDIA, Intel Quick Sync, AMD) found automatically, software fallback
- File and folder transfer with resume and integrity check; send from the
  list, from the menu beside a remote screen, or by dropping files on the window
- Automatic discovery on the local network, pairing with a one-time code,
  encrypted connections
- Service mode for a PC without a monitor: starts with Windows, shows the
  sign-in screen, lock screen and permission prompts
- Wake-on-LAN
- Clipboard text in both directions, picture quality, monitor choice,
  Ctrl+Alt+Del
- `install.bat`, `uninstall.bat`, `allow-firewall.bat` and `diagnose.bat`
