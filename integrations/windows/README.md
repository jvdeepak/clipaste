# Windows desktop installer

Double-click `Clipaste-Setup-2.6.1.4-x64.exe` and follow the setup wizard. It installs
for the current Windows user, adds a Start menu shortcut and an uninstall entry,
and offers automatic startup at sign-in. No administrator privileges, PowerShell
commands, or custom Codex build are needed. The tray app and daemon are native
Rust executables. Windows x64 and Windows OpenSSH Client are required. The app uses your existing SSH configuration
and key authentication. The installer bundles the clipboard daemon. Remote hosts require OpenSSH Unix-domain forwarding and working user crontab support.

Existing `bridge-hosts.json` settings are preserved. Setup gracefully stops the
old bridge and replaces its Startup shortcut. Uninstall stops the app and its
dedicated SSH tunnels; host settings, logs, cached images and remote hooks remain.
An upgrade does not reset per-host stopped/running preferences. Existing TCP bridges migrate to a private Unix socket in an account-owned mode-0700 directory; other ordinary remote users cannot access it. There is no TCP fallback. SSH aliases with inherited forwarding directives are rejected.

If version 2.6.1.1 showed a `Method not found` error for `String.Split` and an empty
host list, install the current version over it from the same Windows account. The updated app
reads the hosts from `%LOCALAPPDATA%\clipaste\bridge-hosts.json`.

Open **Clipaste** from Start or double-click its notification-area icon:

- The host list shows confirmed SSH forwarding, connection attempts and retries.
- Select a host to **Start**, **Stop**, **Reconnect**, read its **Host log**, or
  **Remove** it. Other hosts' connections continue running.
- **Add host** accepts an existing Windows SSH alias and can install/update the
  Codex hook. Remote setup requires `~/.local/bin/uv`, Python 3.11 and crontab; failures
  appear in the app and `setup.log`. Remote Codex still requires one-time `/hooks`
  review. Existing portable hook registrations are preserved.
- The live clipboard pane previews text or an image. Text previews are limited
  to 8,000 characters. **Clear clipboard** empties the current Windows clipboard.
  The Clipaste tray icon shows **I** for an image, **T** for text, and **C** for
  an empty or unsupported clipboard. A green dot means an SSH host is connected.
  Hover over the icon to see the connection count or the number of images collected.
- Right-click the icon for all-host controls, the bridge log, logs folder, or
  **Quit Clipaste and stop bridge**. Closing the dashboard merely hides it.

Clipboard contents are never written to application logs or shown in repeated
popup notifications. Image serving remains loopback-only and server-only mode
preserves normal Windows clipboard formats. The Codex workflow remains: copy an
image, then submit a prompt containing `@clipboard` from your usual Alacritty SSH
session. Text continues to use ordinary terminal paste.

## Screenshot batches over SSH

1. Press **F12** or choose **Screenshot batch** from the Clipaste tray menu or dashboard.
2. Click **Start collecting**, then copy images in Windows. The translucent window shows their order without reclaiming focus when you copy. Use **Previous** and **Next** to review longer batches. All images are checked by default. Uncheck images to omit them, or remove an image to free space. You can close the window while collecting and reopen it from the tray.
3. Click **Finish batch** to keep the checked images and number them in copy order. Submit a remote Codex prompt such as `Compare images 1 and 3 in $clipboards`. The `@clipboards` spelling also works. Use `@clipboard` for the single image on the clipboard.

Open **Batch shortcut…** from the tray, or **Shortcut…** in the batch window.
Press the actual key combination, check the detected name, and choose **Save shortcut**.
**Ctrl+NumPad Delete** matches the physical keypad key. If your keyboard sends
Search, try **Fn+F12** or choose another shortcut. **Turn off** leaves the tray
menu available.

During collection, `$clipboard` supplies no image. Copy another screenshot after
finishing or clearing the batch to resume the single-image workflow.

Each PNG can use up to 32 MiB. The tray keeps up to 160 MiB of encoded images
and thumbnail buffers per batch. Update the remote hook to use longer batches
with hosts configured by the earlier app.

A finished batch stays ready for follow-up prompts. **Clear batch**, **Start collecting**, and quitting Clipaste clear it. It also expires after 24 hours. Images are held on Windows until a marked prompt requests them through the private SSH bridge. For a host you configured before upgrading, select it on the dashboard and click **Update hook…** once.

## Development

The tray app uses native Win32 controls and the Windows OpenSSH client.
`build.ps1` builds both binaries with Cargo, runs isolated tests, and packages
an Inno Setup wizard. Inno Setup 6 or 7
is a build dependency only; pass `-InnoCompiler PATH` if it is not in the default
Inno Setup 6 directory. `-SkipInstaller` builds only the desktop binaries.

`test-desktop.ps1` runs the tray executable's isolated host configuration,
shortcut, and batch tests.
`integrations/codex/test-windows.ps1` tests image delivery through a real SSH host.
Default self-tests perform no network or clipboard access and use a temporary
configuration directory. The installer is currently unsigned.

Snapshots expire after 24 hours. Windows sweeps every minute while the daemon is running and at startup; remote cron sweeps every minute even while the bridge is disconnected. Older conversation image paths expire. Cleanup never follows symlinks or deletes unrelated files. A sleeping machine catches up on resume/startup.
