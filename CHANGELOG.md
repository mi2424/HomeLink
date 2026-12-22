# Changelog

The version is shown at the top of the HomeLink window, beside each PC in the
list, and by `homelink --version`. PCs must run compatible versions to see
each other; HomeLink says so when they do not.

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
