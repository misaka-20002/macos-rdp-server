// What the settings app knows about the server, and starting and stopping it.
import AppKit
import Foundation

struct Stats: Decodable, Equatable {
    var connected = false
    var width = 0, height = 0, fps = 0, bitrate_bps = 0, rtt_ms = 0
    var mac_screens_black: Bool?
}

struct Permissions: Decodable, Equatable {
    var pid = 0
    var screen = false, accessibility = false
}

/// What the server makes of the sign-in settings, or why it refuses them.
struct SignIn: Decodable, Equatable {
    var host: String?, realm: String?, allowed: String?, error: String?
    var kvno: Int?
}

/// The newest logon in the server's log.
struct Logon: Equatable {
    var time: Date, account: String, accepted: Bool

    /// Times in the log are ISO 8601 in UTC.
    static func last(in log: String) -> Logon? {
        // "accepted" is not the end of it: the rest of the logon can still fail.
        let line = log.split(separator: "\n").last {
            $0.contains(" macrdp::kerberos: Kerberos logon complete") || $0.contains(" macrdp::kerberos: Kerberos logon refused")
                || $0.contains(" macrdp::password_logon: Password logon complete")
                || $0.contains(" macrdp::password_logon: Password logon refused")
        }
        guard let line, let account = line.components(separatedBy: "client=\"").dropFirst().first?.prefix(while: { $0 != "\"" }),
              let time = ISO8601DateFormatter().date(from: line.prefix(19) + "Z") else { return nil }
        return Logon(time: time, account: String(account), accepted: line.contains("logon complete"))
    }
}

enum ExtensionState { case on, waiting, off }

/// The app's plug-ins, by the end of their bundle IDs, and the arguments that make the server use each.
enum PlugIn: String, CaseIterable {
    case camera, microphone

    var flags: [String] {
        switch self {
        case .camera: ["--enable-camera-redirection"]
        case .microphone: ["--enable-microphone-redirection", "--remote-speaker"]
        }
    }

    /// Whether the app was built with them; the downloadable one isn't (make-app.sh, PASSKEYS=0).
    static let included = FileManager.default.fileExists(
        atPath: Paths.app.appendingPathComponent("Contents/Library/SystemExtensions").path)
}

/// A file that people sign in with. `new` is chosen but not applied yet.
enum Secret: String, CaseIterable {
    case keytab = "macrdp.keytab", password

    var current: URL { Paths.support.appendingPathComponent(rawValue) }
    var new: URL { Paths.support.appendingPathComponent(rawValue + ".new") }
    var previous: URL { Paths.support.appendingPathComponent(rawValue + ".previous") }

    func store(_ data: Data) -> Bool {
        let files = FileManager.default
        try? files.createDirectory(at: Paths.support, withIntermediateDirectories: true)
        try? files.removeItem(at: new)
        return files.createFile(atPath: new.path, contents: data, attributes: [.posixPermissions: 0o600])
    }

    /// The file before stays, as `previous`.
    func swap(keepPrevious: Bool) -> Bool {
        let files = FileManager.default
        if !keepPrevious {
            try? files.removeItem(at: previous)
            if files.fileExists(atPath: current.path), (try? files.copyItem(at: current, to: previous)) == nil { return false }
        }
        return rename(new.path, current.path) == 0
    }

    func unswap() -> Bool {
        if FileManager.default.fileExists(atPath: previous.path) { return rename(previous.path, current.path) == 0 }
        return unlink(current.path) == 0 // there was none before
    }
}

/// The newest release on GitHub. Only looked up when someone asks.
struct Release: Decodable {
    var tag_name: String, html_url: String

    static let latest = URL(string: "https://api.github.com/repos/misaka-20002/macos-rdp-server/releases/latest")!

    enum Check { case upToDate, newer(String, URL), none, failed }

    static func check(installed: String) async -> Check {
        guard let (data, response) = try? await URLSession.shared.data(from: latest),
              let status = (response as? HTTPURLResponse)?.statusCode else { return .failed }
        if status == 404 { return .none }
        guard status == 200, let release = try? JSONDecoder().decode(Release.self, from: data),
              let page = URL(string: release.html_url), page.scheme == "https", page.host == "github.com" else { return .failed }
        let version = release.tag_name.hasPrefix("v") ? String(release.tag_name.dropFirst()) : release.tag_name
        return version.compare(installed, options: .numeric) == .orderedDescending ? .newer(version, page) : .upToDate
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
    static let certificate = support.appendingPathComponent("cert/cert.pem")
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
        var signIn: SignIn?
        var logon: Logon?
        var certificateEnds: String?
    }

    static let version = Bundle.main.infoDictionary?["CFBundleShortVersionString"] as? String ?? "?"

    enum Outcome { case started, wentBack, failed, refused(String) }

    @Published var status = Status()
    @Published var saved: Settings
    @Published var draft: Settings
    @Published var busy = false
    /// A new key file is waiting to be applied.
    @Published var hasNewKeytab = false
    /// Typed, but not applied yet.
    @Published var newPassword = ""
    @Published var hasPassword = false
    /// The keys that a configuration profile sets (src/policy.rs).
    @Published var managed: Set<String> = []
    /// New sign-in settings go back at this time unless someone logs on with them.
    @Published var provingUntil: Date?
    /// Being installed or removed.
    @Published var changing: Set<PlugIn> = []

    init(sample: Status? = nil) {
        let text = sample == nil ? try? String(contentsOf: Paths.arguments, encoding: .utf8) : nil
        let settings = Settings(text ?? (try? String(contentsOf: Self.defaults, encoding: .utf8)) ?? "")
        saved = settings
        draft = settings
        if let sample {
            status = sample
        } else {
            Secret.allCases.forEach { try? FileManager.default.removeItem(at: $0.new) }
        }
    }

    /// The downloadable app has no virtual security key (make-app.sh).
    static let hasSecurityKey = (try? String(contentsOf: defaults, encoding: .utf8))?
        .split(separator: "\n").contains("--security-key") ?? false

    static let defaults = Paths.scripts.appendingPathComponent("default-arguments")

    func refresh() async {
        await takeManaged()
        let settings = saved
        status = await Task.detached {
            var status = Self.look()
            if !settings.usesPassword { status.signIn = Self.check(settings, Secret.keytab.current) }
            return status
        }.value
        let hasPassword = FileManager.default.fileExists(atPath: Secret.password.current.path)
        if hasPassword != self.hasPassword { self.hasPassword = hasPassword }
    }

    /// Show what a configuration profile fixes, as start.sh passes it.
    private func takeManaged() async {
        let file = FileManager.default.fileExists(atPath: Paths.arguments.path) ? Paths.arguments : Self.defaults
        let (keys, lines) = await Task.detached { () -> (Set<String>, String?) in
            let program = Paths.app.appendingPathComponent("Contents/MacOS/macrdp").path
            let keys = Set((run(program, ["--managed-keys"]) ?? "").split(separator: "\n").map(String.init))
            return (keys, keys.isEmpty ? nil : run(program, ["--managed-arguments", file.path]))
        }.value
        if keys != managed { managed = keys }
        guard let lines, !busy, Settings(lines) != saved else { return }
        if draft == saved { draft = Settings(lines) }
        saved = Settings(lines)
    }

    /// Ask the server's own program, which reads the key file as the server does.
    nonisolated static func check(_ settings: Settings, _ keytab: URL) -> SignIn {
        let (_, output) = runWithCode(Paths.app.appendingPathComponent("Contents/MacOS/macrdp").path,
                                      ["--check-sign-in", keytab.path, settings.allowedUser, settings.domainController,
                                       settings.otherNames])
        return (try? JSONDecoder().decode(SignIn.self, from: Data(output.utf8))) ?? SignIn(error: "macrdp --check-sign-in")
    }

    nonisolated static func lastLogon() -> Logon? {
        guard let log = try? FileHandle(forReadingFrom: Paths.log), let end = try? log.seekToEnd() else { return nil }
        try? log.seek(toOffset: end > 4_000_000 ? end - 4_000_000 : 0)
        return (try? log.readToEnd()).flatMap { Logon.last(in: String(decoding: $0, as: UTF8.self)) }
    }

    /// Take a copy of a key file that the server can use, to be applied later. Returns what is wrong with it.
    func choose(keytab: URL) async -> String? {
        let settings = draft
        let error = await Task.detached { () -> String? in
            guard let key = try? Data(contentsOf: keytab), Secret.keytab.store(key) else { return keytab.path }
            let error = Self.check(settings, Secret.keytab.new).error
            if error != nil { try? FileManager.default.removeItem(at: Secret.keytab.new) }
            return error
        }.value
        hasNewKeytab = error == nil
        return error
    }

    func revert() {
        draft = saved
        hasNewKeytab = false
        newPassword = ""
        try? FileManager.default.removeItem(at: Secret.keytab.new)
    }

    var changed: Bool { draft != saved || newSecret != nil }

    var signInChanged: Bool { newSecret != nil || !Settings.sameSignIn(draft, saved) }

    /// The file to replace, of the way to sign in that the draft has.
    private var newSecret: Secret? {
        draft.usesPassword ? (newPassword.isEmpty ? nil : .password) : (hasNewKeytab ? .keytab : nil)
    }

    /// Why nobody could sign in with the draft.
    private func signInError() async -> String? {
        guard draft.usesPassword else {
            let settings = draft, keytab = hasNewKeytab ? Secret.keytab.new : Secret.keytab.current
            return await Task.detached { Self.check(settings, keytab).error }.value
        }
        if newPassword.isEmpty {
            return FileManager.default.fileExists(atPath: Secret.password.current.path) ? nil
                : L("还没有设置密码", "there is no password yet")
        }
        // The server counts Unicode scalars.
        if newPassword.unicodeScalars.count < Settings.shortestPassword {
            return L("密码至少要 \(Settings.shortestPassword) 个字符", "the password needs at least \(Settings.shortestPassword) characters")
        }
        if newPassword.contains(where: \.isNewline) { return L("密码不能换行", "the password can't have line breaks") }
        return Secret.password.store(Data(newPassword.utf8)) ? nil : Secret.password.new.path
    }

    nonisolated static func look() -> Status {
        var status = Status()
        let program = Paths.app.appendingPathComponent("Contents/MacOS/macrdp").path
        // This app runs the same program too, with other arguments.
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
        status.logon = lastLogon()
        status.certificateEnds = run("/usr/bin/openssl", ["x509", "-noout", "-enddate", "-in", Paths.certificate.path])?
            .trimmingCharacters(in: .whitespacesAndNewlines).replacingOccurrences(of: "notAfter=", with: "")
        status.startsAtLogin = FileManager.default.fileExists(atPath: Paths.login.path)
        return status
    }

    /// Save the draft and start the server with it. If it doesn't come up, go back to the settings before.
    func apply() async -> Outcome {
        busy = true
        defer { busy = false }
        draft.tidy()
        let before = saved, signIn = signInChanged, secret = newSecret
        // Until someone has logged on with a change, the settings to go back to are the ones before it.
        let proven = unproven ?? Proven(signIn: saved, replaced: [])
        if signIn, let error = await signInError() { return .refused(error) }
        guard write(draft), secret.map({ $0.swap(keepPrevious: proven.replaced.contains($0)) }) ?? true else {
            _ = write(before)
            return .failed
        }
        revert(to: draft)
        if signIn {
            proving?.cancel()
            provingUntil = nil
            unproven = Proven(signIn: proven.signIn, replaced: proven.replaced.union(secret.map { [$0] } ?? []))
        }
        let started = Date()
        if await restart() {
            // That it runs doesn't show that anyone can log on, and whoever changed this may only have this way in.
            // Another change meanwhile leaves the wait as it is.
            if signIn { proving = prove(since: started) }
            return .started
        }
        return await goBack(before, signIn: signIn) ? .wentBack : .failed
    }

    private func revert(to settings: Settings) {
        saved = settings
        revert()
    }

    /// The sign-in settings that last worked, while newer ones are in use that nobody has logged on with.
    private struct Proven {
        var signIn: Settings
        /// Their files before are the ones ending in .previous.
        var replaced: Set<Secret>
    }

    private var unproven: Proven?

    private var proving: Task<Void, Never>?
    static var timeToProve: TimeInterval = 600

    private func prove(since start: Date) -> Task<Void, Never> {
        provingUntil = start.addingTimeInterval(Self.timeToProve)
        return Task {
            while let end = provingUntil, !Task.isCancelled {
                try? await Task.sleep(for: .seconds(2))
                let logon = await Task.detached { Self.lastLogon() }.value
                if Task.isCancelled { return }
                if let logon, logon.accepted, logon.time >= start {
                    provingUntil = nil
                    unproven = nil
                } else if Date() > end, !busy {
                    busy = true
                    provingUntil = nil
                    _ = await goBack(saved, signIn: true)
                    busy = false
                }
            }
        }
    }

    /// Start again with `settings`, and with `signIn` with the sign-in settings and files that last worked.
    private func goBack(_ settings: Settings, signIn: Bool) async -> Bool {
        var settings = settings
        if signIn, let proven = unproven {
            settings.takeSignIn(of: proven.signIn)
            guard proven.replaced.map({ $0.unswap() }).allSatisfy({ $0 }) else { return false }
            unproven = nil
        }
        guard write(settings) else { return false }
        saved = settings
        draft = settings
        return await restart()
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
