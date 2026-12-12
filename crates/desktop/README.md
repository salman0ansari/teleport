# Teleport desktop

A native [GPUI](https://www.gpui.rs/) client for the same transfer engine and
tickets as the command line. Build it from the repository root:

```sh
cargo run --locked -p teleport-desktop
```

On Linux, use a graphical X11 or Wayland session with Vulkan drivers, system
fonts and a running XDG desktop portal for the native file picker. Build
dependencies on Debian include `build-essential`, `pkg-config`,
`libfontconfig-dev`, `libfreetype-dev`, `libxkbcommon-dev`,
`libxkbcommon-x11-dev`, and `libwayland-dev`.

- **Share:** Drop files or folders onto the window or use the picker. Review
  the selection, set the ticket lifetime and choose **Create ticket**.
  Copy the ticket privately and leave the app running. **Stop sharing**
  invalidates access; sharing also ends on expiry or app exit.
- **Receive:** Copy a ticket, select **Paste ticket**, then choose a destination
  and **Receive files**. Canceled transfers can reuse verified chunks when you
  retry with the same ticket and directory. Existing files are not replaced.
- For a private LAN transfer, enable **Local network only** on both devices.
  When disabled, the transfer engine can use public relays.

## Local activity and nearby devices

**History** shows the latest 100 local receipts shared with the CLI.
Only successful downloads add a record: direction, time, file count and size.
Clearing requires confirmation and removes all history rows, not files.
If the local database is unavailable, downloads still work.

**Nearby** is opt-in. Opening the tab does not scan. Choose **Search for
3 seconds** to check the LAN for anonymous labels. To appear, create a
share and choose **Show nearby**. This advertises the temporary label and
local network endpoint over mDNS, never the ticket or filenames. **Hide**,
stopping the share, or quitting ends the announcement; cached entries may
linger briefly. Verify the sender separately and exchange the ticket
privately. If multicast is unavailable, paste the ticket directly.

The app never reads the clipboard automatically. Copying a ticket places an
access credential on the system clipboard, including any clipboard history.
The window follows the OS light/dark appearance.

| Shortcut | Action |
| --- | --- |
| Ctrl / Cmd + O | Select files or the receive destination |
| Ctrl / Cmd + Shift + O | Select a folder to share |
| Ctrl / Cmd + H | Show local history |
| Ctrl / Cmd + V | Switch to Receive and paste the ticket |
| Ctrl / Cmd + C | Copy an active share ticket |
| Enter | Start a prepared transfer |
| Escape | Cancel or clear the selection |
| Ctrl / Cmd + W | Close the window |

`cargo test --locked -p teleport-desktop` exercises the desktop worker bridge,
including a local-only share, verified download and sender cancellation.
