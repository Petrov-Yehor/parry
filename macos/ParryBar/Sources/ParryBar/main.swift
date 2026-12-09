import AppKit
import Foundation

// MARK: - JSON model

struct Snapshot: Decodable {
    let id: String?
    let ts: String
    let agent: String
    let action: String
    let command: String?
    let name: String?
    let skipped: String?
}

struct ListOutput: Decodable {
    let project: String
    let snapshots: [Snapshot]
}

// MARK: - CLI helpers

func findParry() -> String? {
    let fm = FileManager.default

    if let env = ProcessInfo.processInfo.environment["PARRY_BIN"], !env.isEmpty {
        let expanded = (env as NSString).expandingTildeInPath
        if fm.isExecutableFile(atPath: expanded) {
            return expanded
        }
    }

    let home = NSHomeDirectory()
    let candidates = [
        "\(home)/.cargo/bin/parry",
        "/opt/homebrew/bin/parry",
        "/usr/local/bin/parry"
    ]
    for path in candidates where fm.isExecutableFile(atPath: path) {
        return path
    }
    return nil
}

func runParry(_ args: [String]) -> (code: Int32, out: String, err: String) {
    guard let bin = findParry() else {
        return (127, "", "parry not found: install it (cargo install parry-cli) or set PARRY_BIN")
    }

    let process = Process()
    process.executableURL = URL(fileURLWithPath: bin)
    process.arguments = args

    let outPipe = Pipe()
    let errPipe = Pipe()
    process.standardOutput = outPipe
    process.standardError = errPipe

    do {
        try process.run()
    } catch {
        return (127, "", "failed to launch parry: \(error.localizedDescription)")
    }

    // Read stderr on another thread so a full stderr pipe cannot block stdout.
    var errData = Data()
    let group = DispatchGroup()
    group.enter()
    DispatchQueue.global().async {
        errData = errPipe.fileHandleForReading.readDataToEndOfFile()
        group.leave()
    }
    let outData = outPipe.fileHandleForReading.readDataToEndOfFile()
    group.wait()
    process.waitUntilExit()

    let out = String(data: outData, encoding: .utf8) ?? ""
    let err = String(data: errData, encoding: .utf8) ?? ""
    return (process.terminationStatus, out, err)
}

// MARK: - Formatting helpers

func truncate(_ s: String, _ max: Int) -> String {
    if s.count <= max { return s }
    return String(s.prefix(max)) + "…"
}

func formatTime(_ ts: String) -> String {
    let iso = ISO8601DateFormatter()
    iso.formatOptions = [.withInternetDateTime, .withFractionalSeconds]
    guard let date = iso.date(from: ts) else { return ts }

    let df = DateFormatter()
    df.dateFormat = "HH:mm:ss"
    df.locale = Locale.current
    df.timeZone = TimeZone.current
    return df.string(from: date)
}

// MARK: - App delegate

class AppDelegate: NSObject, NSApplicationDelegate, NSMenuDelegate {
    var statusItem: NSStatusItem!

    var projectPath: String? {
        get {
            if let stored = UserDefaults.standard.string(forKey: "projectPath"), !stored.isEmpty {
                return stored
            }
            if let env = ProcessInfo.processInfo.environment["PARRY_PROJECT"], !env.isEmpty {
                return env
            }
            return nil
        }
        set {
            UserDefaults.standard.set(newValue, forKey: "projectPath")
        }
    }

    func applicationDidFinishLaunching(_ notification: Notification) {
        NSApp.setActivationPolicy(.accessory)

        statusItem = NSStatusBar.system.statusItem(withLength: NSStatusItem.variableLength)
        if let button = statusItem.button {
            let image = NSImage(systemSymbolName: "clock.arrow.circlepath", accessibilityDescription: "Parry")
            image?.isTemplate = true
            button.image = image
        }

        let menu = NSMenu()
        menu.delegate = self
        statusItem.menu = menu
    }

    // MARK: Menu

    func menuNeedsUpdate(_ menu: NSMenu) {
        menu.removeAllItems()

        guard let project = projectPath else {
            addDisabled(menu, "No project selected")
            addFooter(menu)
            return
        }

        let folderName = (project as NSString).lastPathComponent
        addDisabled(menu, folderName)

        let result = runParry(["list", "--json", "--limit", "5", "--project", project])
        if result.code != 0 {
            let firstLine = result.err.split(separator: "\n", maxSplits: 1, omittingEmptySubsequences: false).first.map(String.init) ?? ""
            let msg = firstLine.isEmpty ? "parry list failed (exit \(result.code))" : firstLine
            addDisabled(menu, truncate(msg, 80))
        } else if let data = result.out.data(using: .utf8),
                  let list = try? JSONDecoder().decode(ListOutput.self, from: data) {
            if list.snapshots.isEmpty {
                addDisabled(menu, "No snapshots yet")
            } else {
                for snap in list.snapshots {
                    let time = formatTime(snap.ts)
                    let prefix = snap.skipped != nil ? "NO SNAPSHOT: " : ""
                    let detail: String
                    if let name = snap.name {
                        detail = "checkpoint \(name)"
                    } else if let command = snap.command {
                        detail = command
                    } else {
                        detail = snap.action
                    }
                    let title = "\(time)  \(snap.agent)  \(prefix)\(detail)"
                    addDisabled(menu, truncate(title, 60))
                }
            }
        } else {
            addDisabled(menu, "Could not parse parry list output")
        }

        addFooter(menu)
    }

    private func addDisabled(_ menu: NSMenu, _ title: String) {
        let item = NSMenuItem(title: title, action: nil, keyEquivalent: "")
        item.isEnabled = false
        menu.addItem(item)
    }

    private func addFooter(_ menu: NSMenu) {
        menu.addItem(NSMenuItem.separator())

        let undo = NSMenuItem(title: "Undo last command", action: #selector(undoLast), keyEquivalent: "")
        undo.target = self
        undo.isEnabled = projectPath != nil
        menu.addItem(undo)

        let openUI = NSMenuItem(title: "Open in Terminal (parry ui)", action: #selector(openUI), keyEquivalent: "")
        openUI.target = self
        menu.addItem(openUI)

        let choose = NSMenuItem(title: "Choose project…", action: #selector(chooseProject), keyEquivalent: "")
        choose.target = self
        menu.addItem(choose)

        menu.addItem(NSMenuItem.separator())

        let quit = NSMenuItem(title: "Quit", action: #selector(NSApplication.terminate(_:)), keyEquivalent: "q")
        quit.target = NSApp
        menu.addItem(quit)
    }

    // MARK: Actions

    @objc func undoLast() {
        guard let project = projectPath else { return }
        let folderName = (project as NSString).lastPathComponent

        NSApp.activate(ignoringOtherApps: true)

        let alert = NSAlert()
        alert.messageText = "Undo the last agent command in \(folderName)?"
        alert.informativeText = "Runs: parry undo. A pre-restore snapshot is taken first, so this can be undone too."
        alert.addButton(withTitle: "Undo")
        alert.addButton(withTitle: "Cancel")

        guard alert.runModal() == .alertFirstButtonReturn else { return }

        let result = runParry(["undo", "--project", project, "-r", "menu bar"])

        let done = NSAlert()
        if result.code == 0 {
            done.messageText = "Done"
        } else {
            done.messageText = "Undo failed"
        }
        let combined = result.out + result.err
        done.informativeText = String(combined.suffix(1000))
        done.runModal()
    }

    @objc func openUI() {
        guard let project = projectPath else { return }
        guard let parryPath = findParry() else {
            NSApp.activate(ignoringOtherApps: true)
            let alert = NSAlert()
            alert.messageText = "parry not found"
            alert.informativeText = "parry not found: install it (cargo install parry-cli) or set PARRY_BIN"
            alert.runModal()
            return
        }

        let escapedProject = escapeForAppleScript(project)
        let escapedParry = escapeForAppleScript(parryPath)
        let script = "tell application \"Terminal\" to do script \"cd \" & quoted form of \"\(escapedProject)\" & \" && \" & quoted form of \"\(escapedParry)\" & \" ui\""

        let process = Process()
        process.executableURL = URL(fileURLWithPath: "/usr/bin/osascript")
        process.arguments = [
            "-e", script,
            "-e", "tell application \"Terminal\" to activate"
        ]
        do {
            try process.run()
            process.waitUntilExit()
        } catch {
            NSApp.activate(ignoringOtherApps: true)
            let alert = NSAlert()
            alert.messageText = "Could not open Terminal"
            alert.informativeText = error.localizedDescription
            alert.runModal()
        }
    }

    private func escapeForAppleScript(_ s: String) -> String {
        return s
            .replacingOccurrences(of: "\\", with: "\\\\")
            .replacingOccurrences(of: "\"", with: "\\\"")
    }

    @objc func chooseProject() {
        NSApp.activate(ignoringOtherApps: true)

        let panel = NSOpenPanel()
        panel.canChooseDirectories = true
        panel.canChooseFiles = false
        panel.allowsMultipleSelection = false
        panel.prompt = "Choose"

        if panel.runModal() == .OK, let url = panel.url {
            projectPath = url.path
        }
    }
}

// MARK: - Entry point

let app = NSApplication.shared
let delegate = AppDelegate()
app.delegate = delegate
app.run()
