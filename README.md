<p align="center"><img src="docs/images/kurumi-overview-banner.png" alt="Kurumi for Windows: download Kurumi.exe, double-click it, then click Fix" width="100%"></p>

# Kurumi for Windows

**A small app that sets this computer's clock from a Network Time Protocol (NTP) server, in one click.**
This is a Rust Windows edition of [Kurumi](https://github.com/o5k/kurumi) by [osk](https://osk.sh/). Double-click `Kurumi.exe`, see how far the clock is off, and click **Fix**.

No installer, no .NET runtime, no Python. Just one small program (376 KB).

<p align="center">
  <img alt="Windows 10/11" src="https://img.shields.io/badge/Windows-10%20%7C%2011-0078D6?logo=windows&logoColor=white">
  <img alt="Rust" src="https://img.shields.io/badge/Rust-edition%202021-dea584?logo=rust&logoColor=white">
  <img alt="376 KB exe" src="https://img.shields.io/badge/download-376%20KB-22d3ee">
  <img alt="No installer" src="https://img.shields.io/badge/installer-none-2dd4bf">
  <a href="LICENSE.md"><img alt="Licence: MIT" src="https://img.shields.io/badge/licence-MIT-blue"></a>
</p>

## Contents

- [Quick start](#quick-start)
- [What you need](#what-you-need)
- [What you can do](#what-you-can-do)
- [Build from source](#build-from-source)
- [Troubleshooting](#troubleshooting)
- [Credits and licence](#credits-and-licence)

## Quick start

1. Download the latest **[Release](https://github.com/Milkymoomoo/Kurumi-Windows/releases/latest)** and unzip it anywhere you like. (You can also [build from source](#build-from-source).)
2. Double-click **`Kurumi.exe`**. Windows will ask for administrator approval, because setting the clock needs it.
3. Check that the time server looks right (the default is `pool.ntp.org`), then click **Fix**.

> [!TIP]
> Tick **Run in the system tray and hide from the taskbar** to keep Kurumi handy. It syncs the clock once a minute. Double-click the tray icon to show the window again. Right-click the tray icon for About and Exit.

## What you need

| | |
|---|---|
| **System** | Windows 10 or 11 (64-bit) |
| **Network** | A path to an NTP server on UDP port 123. The default is [pool.ntp.org](https://www.ntppool.org/) |
| **Permission** | Administrator approval to set the clock. You can still open the window and check a server without it, by running `Kurumi.exe --no-elevate` |

If you use the prebuilt program from the Releases page, you do not need to install Rust or anything else.

## What you can do

<p align="center"><img src="docs/images/ui-feature-guide.png" alt="Annotated Kurumi window showing the status sentence, live clocks and difference, next-sync countdown, time server and Check server, the system tray option, and the Fix button" width="100%"></p>

### Plain-English status, live clocks, and the exact difference

The top of the window tells you what just happened, in a normal sentence. Under that you can see **This computer**, **Network time**, and the **Difference** down to a millisecond. After a successful sync it will say something like: *Set the clock from pool.ntp.org. Before, your clock is 1 ms ahead. Now, your clock is within 1 ms.*

### Pick a time server, and check it first

A drop-down lists well-known public servers (`pool.ntp.org`, `time.cloudflare.com`, `time.google.com`, `time.windows.com`, `time.apple.com`, `time.nist.gov`, and `ntp.ubuntu.com`). You can also type another hostname or IP address. **Check server** asks that server whether it is live, without changing the clock, and reports the stratum, round-trip time, and current difference.

### Sync once a minute, or click Fix now

Kurumi measures the clock once a minute and can set it automatically. The window shows a **Next sync** countdown. **Fix** runs a sync immediately. If the clock is already within 1 ms, Kurumi leaves it alone, because Windows can only set the time to the nearest millisecond.

### Run in the system tray

Tick the box to hide Kurumi from the taskbar and keep a tray icon instead. Closing the window then hides it rather than exiting. **Exit** (in the window or the tray menu) closes the program for good.

### Built-in checks from the command line

You can also run Kurumi from Command Prompt or PowerShell:

```text
Kurumi.exe --check [server]
    Ask one time server whether it is live. The default is pool.ntp.org.

Kurumi.exe --self-test
    Run the built-in checks and print PASS or FAIL.

Kurumi.exe --no-elevate
    Open the window without asking for administrator approval.

Kurumi.exe --help
    Show this text.
```

`kurumi.cfg` is saved next to the program and remembers your time server and tray setting. It is not part of the source repo.

## Build from source

You need the [Rust toolchain](https://rustup.rs/) for 64-bit Windows (the MSVC build) and a Windows 10 SDK, because `rc.exe` attaches the icon and the application manifest.

```text
git clone https://github.com/Milkymoomoo/Kurumi-Windows.git
cd Kurumi-Windows
cargo test
cargo build --release
```

The program is `target\release\Kurumi.exe`. It is linked with the static C runtime, so it does not need a separate Visual C++ package.

This edition was checked on Windows 11 with Rust 1.98.1: `cargo test` reported 16 passed, 0 failed, and `Kurumi.exe --self-test` printed `SELFTEST PASS`.

## Troubleshooting

| Problem | Fix |
|---|---|
| Windows asks for administrator approval | That is expected when Kurumi may need to set the clock. Choose Yes. To look without setting the clock, run `Kurumi.exe --no-elevate`. |
| "Could not sync" or "Timed out" | Check your network and firewall for UDP port 123, try **Check server**, or pick another time server from the list. |
| "The tray icon could not be added" | The window still works. Untick the tray option if you do not need it. |
| A second window does not open | Only one copy of Kurumi runs at a time. Use the window that is already open, or double-click the tray icon. |
| "Administrator approval is required to set the clock" | Close Kurumi and start `Kurumi.exe` again, then approve the Windows prompt. |

## Credits and licence

- **Kurumi** was created by **osk**. Original project: [github.com/o5k/kurumi](https://github.com/o5k/kurumi) · website: [kurumi.osk.sh](https://kurumi.osk.sh/) · [osk.sh](https://osk.sh/). This edition is a from-scratch Rust rewrite for Windows. It adds the system tray, a list of time servers, a **Check server** button, automatic once-a-minute sync, live clocks, and built-in tests. The name, the idea, and the "just click Fix" design are osk's.
- Licence: [MIT](LICENSE.md), same as the original. osk's copyright notice is preserved. See also [NOTICE](NOTICE).
