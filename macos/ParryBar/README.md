# ParryBar (macOS menu bar, experimental skeleton)

A menu-bar icon for Parry. It shows the last 5 snapshots of one project (time, agent, command), **Undo last command**, and **Open in Terminal (parry ui)**.

It never touches the Parry store directly: it only runs the `parry` CLI (`parry list --json`, `parry undo`) through `Process`.

Not signed, not notarized, not in the App Store.

## Run

Needs Xcode command line tools (Swift 5.9+), macOS 13+, and `parry` 0.5.0+ (for `parry list --json`).

```sh
cd macos/ParryBar
swift build
PARRY_PROJECT=/path/to/your/project .build/debug/ParryBar
```

- `parry` is looked up in `PARRY_BIN`, then `~/.cargo/bin/parry`, `/opt/homebrew/bin/parry`, `/usr/local/bin/parry` (apps started from Finder do not see your shell `PATH`).
- The project can also be picked in the menu (**Choose project…**); it is remembered.
- Quit from the menu. There is no Dock icon.

## Status

- Builds with `swift build` (checked with Swift 6.4.2 on macOS 27). Starts and stays running.
- The menu items were **not clicked in a test**: check them by hand.
