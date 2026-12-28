// What the settings app knows about the server, and starting and stopping it.
import AppKit
import Foundation

struct Stats: Decodable, Equatable {
    var connected = false
    var width = 0, height = 0, fps = 0, bitrate_bps = 0, rtt_ms = 0
}

struct Permissions: Decodable, Equatable {
    var pid = 0
    var screen = false, accessibility = false
}

enum ExtensionState { case on, waiting, off }

/// The app's plug-ins, by the end of their bundle IDs, and the argument that makes the server use each.
enum PlugIn: String, CaseIterable {
    case securityKey = "security-key", camera, microphone

    var flag: String {
        switch self {
        case .securityKey: "--security-key"
        case .camera: "--enable-camera-redirection"
        case .microphone: "--enable-microphone-redirection"
        }
    }
}

/// The output of a program, or nil if it failed. Never on the main thread.
@discardableResult
func run(_ program: String, _ arguments: [String]) -> String? {
    let (code, output) = runWithCode(program, arguments)
    return code == 0 ? output : nil
}

func runWithCode(_ program: String, _ arguments: [String]) -> (Int32, String) {
    let process = Process(), pipe = Pipe()
    process.executableURL = URL(fileURLWithPath: program)
    process.arguments = arguments
    process.standardOutput = pipe
    process.standardError = FileHandle.nullDevice
    process.standardInput = FileHandle.nullDevice
    guard (try? process.run()) != nil else { return (-1, "") }
    let output = pipe.fileHandleForReading.readDataToEndOfFile()
    process.waitUntilExit()
    return (process.terminationStatus, String(decoding: output, as: UTF8.self))
}

enum Paths {
    /// This app is `<server's app>/Contents/Helpers/Settings.app`.
    static let app = Bundle.main.bundleURL.deletingLastPathComponent().deletingLastPathComponent()
        .deletingLastPathComponent()
    static let appID = Bundle(url: app)?.bundleIdentifier ?? "io.github.misaka-20002.macos-rdp-server"
    static let scripts = app.appendingPathComponent("Contents/Resources")
    static let home = FileManager.default.homeDirectoryForCurrentUser
    static let support = home.appendingPathComponent("Library/Application Support/macOS RDP Server")
    static let arguments = support.appendingPathComponent("arguments")
    static let login = home.appendingPathComponent("Library/LaunchAgents/\(appID).login.plist")
    static let log = home.appendingPathComponent("Library/Logs/macrdp.log")
    static let status = home.appendingPathComponent("Library/Application Support/macrdp")
}

@MainActor
final class Server: ObservableObject {
    struct Status: Equatable {
        var pid: Int?
        var address: String?
        var stats = Stats()
        var permissions: Permissions?
        var plugIns: [PlugIn: ExtensionState] = [:]
        var startsAtLogin = false
    }

    enum Outcome { case started, wentBack, failed }

    @Published var status = Status()
    @Published var saved: Settings
    @Published var draft: Settings
    @Published var busy = false
    /// Being installed or removed.
    @Published var changing: Set<PlugIn> = []

    init(sample: Status? = nil) {
        let text = sample == nil ? try? String(contentsOf: Paths.arguments, encoding: .utf8) : nil
        let settings = Settings(text ?? (try? String(contentsOf: Self.defaults, encoding: .utf8)) ?? "")
        saved = settings
        draft = settings
        if let sample { status = sample }
    }

    static let defaults = Paths.scripts.appendingPathComponent("default-arguments")

    func refresh() async {
        status = await Task.detached { Self.look() }.value
    }

    nonisolated static func look() -> Status {
        var status = Status()
        let program = Paths.app.appendingPathComponent("Contents/MacOS/macrdp").path
        // Browsers run the same program, with other arguments, for the extension.
        status.pid = run("/usr/bin/pgrep", ["-u", String(getuid()), "-f", "^" + program + " --bind "])?
            .split(separator: "\n").first.flatMap { Int($0) }
        if let pid = status.pid {
            let listening = run("/usr/sbin/lsof", ["-nP", "-a", "-p", String(pid), "-iTCP", "-sTCP:LISTEN", "-Fn"])
            // The drives' own server listens on 127.0.0.1.
            status.address = listening?.split(separator: "\n").map(String.init)
                .first { $0.hasPrefix("n") && !$0.hasPrefix("n127.0.0.1") }.map { String($0.dropFirst()) }
            let socket = Paths.status.appendingPathComponent("stats.sock").path
            if let json = run("/usr/bin/nc", ["-U", "-w", "1", socket]),
               let stats = try? JSONDecoder().decode(Stats.self, from: Data(json.utf8)) {
                status.stats = stats
            }
            if let json = try? Data(contentsOf: Paths.status.appendingPathComponent("permission-status.json")),
               let permissions = try? JSONDecoder().decode(Permissions.self, from: json), permissions.pid == pid {
                status.permissions = permissions
            }
        }
        for line in (run("/usr/bin/systemextensionsctl", ["list"]) ?? "").split(separator: "\n") {
            for plugIn in PlugIn.allCases where line.contains("\(Paths.appID).\(plugIn.rawValue) (") {
                if line.contains("[activated enabled]") {
                    status.plugIns[plugIn] = .on
                } else if line.contains("waiting for user"), status.plugIns[plugIn] == nil {
                    status.plugIns[plugIn] = .waiting
                }
            }
        }
        status.startsAtLogin = FileManager.default.fileExists(atPath: Paths.login.path)
        return status
    }

    /// Save the draft and start the server with it. If it doesn't come up, go back to the settings before.
    func apply() async -> Outcome {
        busy = true
        defer { busy = false }
        let before = saved
        guard write(draft) else { return .failed }
        if await restart() {
            saved = draft
            return .started
        }
        guard write(before) else { return .failed }
        return await restart() ? .wentBack : .failed
    }

    func start() async -> Outcome {
        busy = true
        defer { busy = false }
        return await restart() ? .started : .failed
    }

    func stop() async {
        busy = true
        defer { busy = false }
        if let pid = status.pid { kill(pid_t(pid), SIGTERM) }
        for _ in 0..<20 where status.pid != nil {
            try? await Task.sleep(for: .milliseconds(500))
            await refresh()
        }
    }

    func startAtLogin(_ on: Bool) async {
        await Task.detached {
            _ = run("/bin/bash", [Paths.scripts.appendingPathComponent("start-at-login.sh").path, on ? "on" : "off"])
        }.value
        await refresh()
    }

    enum Change { case done, afterRestart, failed(String) }

    /// Install or remove a plug-in. macOS only takes this from the app that the plug-in is in.
    func change(_ plugIn: PlugIn, install: Bool) async -> Change {
        changing.insert(plugIn)
        defer { changing.remove(plugIn) }
        let (code, output) = await Task.detached {
            runWithCode(Paths.app.appendingPathComponent("Contents/MacOS/macrdp").path,
                        ["--system-extension", install ? "install" : "remove", plugIn.rawValue])
        }.value
        await refresh()
        switch code {
        case 0: return .done
        case 2: return .afterRestart
        default: return .failed(output.trimmingCharacters(in: .whitespacesAndNewlines))
        }
    }

    private func write(_ settings: Settings) -> Bool {
        try? FileManager.default.createDirectory(at: Paths.support, withIntermediateDirectories: true)
        return (try? settings.text.write(to: Paths.arguments, atomically: true, encoding: .utf8)) != nil
    }

    /// Whether the new server listens, and still does after a moment.
    private func restart() async -> Bool {
        await Task.detached {
            _ = run("/bin/bash", [Paths.scripts.appendingPathComponent("start.sh").path])
        }.value
        var steady = 0
        for _ in 0..<30 {
            try? await Task.sleep(for: .seconds(1))
            await refresh()
            steady = status.address == nil ? 0 : steady + 1
            if steady == 3 { return true }
        }
        return false
    }
}
