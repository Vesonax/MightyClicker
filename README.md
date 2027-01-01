# MightyClicker

MightyClicker is an unofficial Windows desktop utility for Roblox (Mighty Omega) that combines a hold-to-click autoclicker and a key remapper. It runs in the background, lives in the system tray and by default only clicks and remaps keys while Roblox is in the foreground.

I made it for Mighty Omega, where combat needs repeated left clicks at a steady rate and fast access to three skills bound to `5`, `6`, `7`. Doing that on the keyboard directly is awkward and tiring; other autoclickers I tried either clicked outside the game, kept firing after I let go of the mouse, got stuck when switching windows or came with bloat I did not want running next to a game. I wanted a small native tool that clicks only while I physically hold the mouse button, turns `E` / `X` / `C` into `5` / `6` / `7` cleanly, shuts off immediately when I switch away from Roblox and can be toggled from anywhere with one key.

Everything goes through standard Win32 input APIs (`SendInput` and low-level input hooks). No DLL injection, no reading or writing game memory, no drivers.

## Features

- **Hold-to-click autoclicker**: clicks while the physical left mouse button is held and stops on release, on window switch or on toggle. Configurable CPS (1–1000) and an Unlimited mode without an artificial rate cap.
- **Key remapping**: default binds are `E → 5`, `X → 6`, `C → 7`. Press and hold work: holding `E` sends and holds `5`, releasing `E` releases `5`. Several binds can be held at once, and they can be edited in the window by clicking a key cap and pressing a key (Esc cancels).
- **Global toggle key**: `F2` by default, remappable, edge-triggered so holding it does not toggle repeatedly. Works regardless of focus.
- **Active-window restriction**: input is modified only while a window belonging to a configured process (default `RobloxPlayerBeta.exe`) is in the foreground, visible and not minimized. The process name is checked, not the window title. Leaving Roblox suspends the tool, stops any click series and releases any keys it pressed. Returning to Roblox does not resume old clicks or keys.
- **Three states**: `Disabled`, `Active` (enabled and target window focused, or window restriction off), `Suspended` (enabled, but target window is not focused). One component owns the state; the window, tray, overlay and CLI all read the same state.
- **Overlay** — a translucent status indicator sits just above the taskbar on the game monitor. The bright pink outline marks active input, amber means paused and grey means disabled. Click it to toggle without leaving the game.
- **System tray**: the tooltip shows the state. Menu items open the window, toggle the tool, open diagnostics or exit. Close button behaviour is explicit (by default it turns the tool off and hides the window to the tray).
- **Diagnostics window**: actual CPS, click and series counts, events emitted after stop, remapped key count, first-click and stop latency (mean / p50 / p95 / max), click intervals, CPU and private memory. Timestamps use `QueryPerformanceCounter`.
- **TOML configuration**: stored at `%APPDATA%\MightyClicker\config.toml`. Validated on load, saved atomically. If the file is corrupt, it is backed up next to the original and replaced with defaults. The Reset button restores defaults and keeps the selected language.

![MightyClicker desktop interface](docs/interface.png)

## Installation and first run

1. Build a release executable or take `MightyClicker.exe` from `target\release\`.
2. Run `MightyClicker.exe`. Only one instance can run at a time; launching it again brings up the existing window.
3. Use **ENG / RU** to change the interface language. English is the default.
4. Click either side of a binding, then press a key. **Add** takes two consecutive presses. **Esc** cancels. The editor works with Roblox closed or in the background, including when the clicker and remapper are disabled. Reusing an input key shows a warning and keeps the existing rows.
5. Press **F2** or use the main switch to enable. By default the indicator stays amber until you focus Roblox. To change the toggle key, click its label next to the switch.

The editor switches from a single column to two columns as it widens. Scroll to access additional bindings on smaller screens. Windows display scaling is applied per monitor. The overlay follows the visible game window, falling back to the editor display. With the window restriction off, it follows the foreground application.

## Command line

```
MightyClicker.exe                     start the application
MightyClicker.exe --config <file>     use a specific configuration file
MightyClicker.exe --reset-config      rewrite the configuration with defaults
MightyClicker.exe --toggle            toggle the running instance on/off
MightyClicker.exe --enable            enable the running instance
MightyClicker.exe --disable           disable the running instance
MightyClicker.exe --show              show the window of the running instance
MightyClicker.exe --exit              terminate the running instance
```

## Configuration

Default configuration with comments is in [`config/default.toml`](config/default.toml).

```toml
toggle_key = "F2"

[autoclicker]
enabled = true
unlimited = false
cps = 100

[remap]
enabled = true
binds = [
    { from = "E", to = "5" },
    { from = "X", to = "6" },
    { from = "C", to = "7" },
]

[target]
active_window_only = true
processes = ["RobloxPlayerBeta.exe"]

[ui]
language = "en"   # "en" or "ru"
start_minimized = false
overlay = true

[tray]
close_action = "disable-and-hide"   # "disable-and-hide", "hide" or "exit"
minimize_to_tray = true
```

Close the application before editing `config.toml` by hand: running instances overwrite the file with their in-memory settings when you change anything in the UI.

## Building

Requirements: Windows 10/11 x64, Rust stable (`x86_64-pc-windows-msvc`) and Visual Studio 2022 Build Tools with the C++ workload (MSVC linker and Windows SDK).

```
cargo build --release -p mightyclicker
```

Output: `target\release\MightyClicker.exe`. Full instructions and project layout are in [`docs/BUILD.md`](docs/BUILD.md).

## Testing and performance

The repository contains a local test stand (`tools/test-stand`) that starts the real executable, injects input, switches foreground windows and compares timestamps from three places on one monotonic clock: the input driver, observer low-level hooks and the target window's `WM_INPUT` / window messages.

- [UI regression checks](docs/TESTING.md)
- Known limitations: [`docs/LIMITATIONS.md`](docs/LIMITATIONS.md)
