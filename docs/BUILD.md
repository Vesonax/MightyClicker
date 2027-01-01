# Building MightyClicker

## Requirements

- Windows 10/11 x64
- Rust toolchain with the `x86_64-pc-windows-msvc` target (rustup default on Windows), Rust 1.80 or newer
- Visual Studio 2022 Build Tools (or IDE) with the **Desktop development with C++** workload: MSVC linker and Windows SDK (`rc.exe` is used to embed the icon)
- Nothing else: all GUI, input and configuration code has no native dependencies beyond Windows

Check the toolchain:

```
cargo --version
rustc --version
where link.exe        (or run from a "x64 Native Tools Command Prompt")
```

## Build

From the repository root:

```
cargo build --release -p mightyclicker
```

The executable is `target\release\MightyClicker.exe`. It is a standalone native binary (no runtime, no installer); the Slint UI is compiled in and the icon is embedded as a Windows resource. It can be copied anywhere and runs without a development environment.

To build the local test stand as well:

```
cargo build --release --workspace
```

## Command line

```
MightyClicker.exe                     start the application
MightyClicker.exe --config <file>     use another configuration file
MightyClicker.exe --reset-config      rewrite the configuration with defaults
MightyClicker.exe --toggle            toggle the running instance on/off
MightyClicker.exe --enable            enable the running instance
MightyClicker.exe --disable           disable the running instance
MightyClicker.exe --show              show the window of the running instance
MightyClicker.exe --exit              terminate the running instance
```

Only one instance runs at a time; a second launch shows the existing window.

## Tests

Unit tests (configuration, key naming, diagnostics ring buffers, engine runtime mapping):

```
cargo test -p mightyclicker
```

The local test stand (injects input, starts and stops the real executable, writes a report — see `docs/TESTING.md` for UI checks):

```
cargo run --release -p mc-test-stand -- suite --out results\full
```

Close any running MightyClicker instance first; the stand moves the mouse pointer and switches foreground windows while it runs.

## Project layout

```
Cargo.toml, Cargo.lock     workspace: the application and its tools
build.rs                   Slint compilation + Windows resources
assets/                    icon (.ico/.png) and resource script
config/default.toml        documented default configuration
src/
  main.rs                  startup, single instance, command line, thread lifecycle
  engine/                  input hooks thread, clicker thread, shared state, traces
  ui.rs                    Slint glue (timers, window behaviour)
  overlay.rs               native Win32 indicator and monitor work areas
  config.rs, keys.rs       TOML configuration, key naming
  diagnostics.rs           lock-free latency counters
  input.rs, win.rs, clock.rs, logging.rs
ui/                        Slint markup (main window, tray, diagnostics, widgets)
tools/test-stand/          local test stand: target window, input driver, observer hooks, analyzer
tools/icon-gen/            generates the icon set in assets/
docs/                      build, testing and limitations notes
```
