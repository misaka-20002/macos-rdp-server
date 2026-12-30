import Foundation

/// Chinese or English, as the Mac is set.
func L(_ chinese: String, _ english: String) -> String { isChinese ? chinese : english }
private let isChinese = Locale.preferredLanguages.first?.hasPrefix("zh") == true

/// As the manager says it (link/src/check.rs).
struct Finding: Decodable, Identifiable {
    struct Text: Decodable {
        let zh: String
        let en: String
        var here: String { L(zh, en) }
    }
    enum Level: String, Decodable { case good, note, bad }

    let level: Level
    let what: Text
    let more: Text?
    /// The arguments of service.sh that put it right.
    let fix: [String]
    /// The Mac account that this says can connect, if it is one. Older services don't say it.
    var person: String?
    var id: String { what.en }
}

extension Finding {
    init(_ level: Level, _ what: String, more: String? = nil, fix: [String] = []) {
        self.init(level: level, what: Text(zh: what, en: what), more: more.map { Text(zh: $0, en: $0) }, fix: fix)
    }
}

/// What a program printed, and whether it worked.
private struct Done {
    let output: String
    let errors: String
    let code: Int32
    var worked: Bool { code == 0 }
}

private func run(_ program: String, _ arguments: [String], input: String? = nil) async -> Done {
    await withCheckedContinuation { done in
        DispatchQueue.global().async {
            let process = Process(), output = Pipe(), errors = Pipe()
            process.executableURL = URL(fileURLWithPath: program)
            process.arguments = arguments
            process.standardOutput = output
            process.standardError = errors
            let typed = input.map { _ in Pipe() }
            // It fits into the pipe. Before the program runs, which may not wait for it.
            if let input, let typed {
                process.standardInput = typed
                try? typed.fileHandleForWriting.write(contentsOf: Data(input.utf8))
                try? typed.fileHandleForWriting.close()
            }
            do { try process.run() } catch {
                done.resume(returning: Done(output: "", errors: error.localizedDescription, code: 1))
                return
            }
            // Both are short, so neither pipe fills up while the other one is read.
            let printed = output.fileHandleForReading.readDataToEndOfFile()
            let complained = errors.fileHandleForReading.readDataToEndOfFile()
            process.waitUntilExit()
            done.resume(returning: Done(output: String(decoding: printed, as: UTF8.self),
                                        errors: String(decoding: complained, as: UTF8.self),
                                        code: process.terminationStatus))
        }
    }
}

@MainActor
final class Service: ObservableObject {
    /// What service.sh installs, and where.
    static let folder = "/Library/Application Support/macrdp-main-service"
    private static let sockets = "/var/run/io.github.misaka-20002.macos-rdp-server"

    /// This app, where macOS takes drivers from it.
    static let app = "/Applications/macOS RDP Setup.app"

    enum State { case missing, older, current }

    @Published private(set) var state = State.missing
    @Published private(set) var findings: [Finding] = []
    /// What is being done right now.
    @Published private(set) var busy: String?
    @Published var trouble: String?
    /// Of the login card that is being made.
    @Published private(set) var pin: String?
    @Published var names = ""
    @Published var kdc = ""
    @Published var port = "3389"
    @Published var udp = false
    @Published var confirm = false
    /// Minutes, or 0 for never.
    @Published var idle = 0
    @Published var longest = 0
    /// Options of the agent for the keyboard, without their "--".
    @Published var keys: Set<String> = []
    @Published private(set) var accounts: [String] = []

    /// Empty if the app was built without them, or isn't installed yet.
    @Published private(set) var drivers: [Driver: Driver.State] = [:]

    /// The Mac's computer account in the domain, once it has joined.
    @Published private(set) var joined: Computer?
    /// The same while it is being chosen.
    @Published var choice = Computer()
    /// The password that the administrator's command gives the account. The service replaces it at once.
    @Published private(set) var oneTime: String?
    /// Nobody has to see the one-time password.
    @Published private(set) var joinsItself = false
    /// The domain controller that has just made the account.
    private var joinsAt: String?
    /// The programs in this app.
    private let programs = Bundle.main.resourceURL?.appendingPathComponent("service").path ?? ""

    init() {
        look()
        read()
    }

    /// What was chosen at the last installation.
    private func read() {
        let settings = Self.lines(of: "settings")
        names = settings["names"] ?? names
        kdc = settings["kdc"] ?? kdc
        port = settings["port"] ?? port
        udp = settings["udp"] == "on"
        confirm = settings["confirm"] == "on"
        idle = settings["idle"].flatMap(Int.init) ?? 0
        longest = settings["longest"].flatMap(Int.init) ?? 0
        let job = NSDictionary(contentsOfFile: "/Library/LaunchAgents/io.github.misaka-20002.macos-rdp-server.agent.plist")
        let options = job?["ProgramArguments"] as? [String] ?? []
        keys = Set(options.filter { $0.hasPrefix("--") }.map { String($0.dropFirst(2)) })
    }

    /// What service.sh wrote, one name=value a line.
    private static func lines(of file: String) -> [String: String] {
        let text = (try? String(contentsOfFile: "\(folder)/\(file)", encoding: .utf8)) ?? ""
        return text.split(separator: "\n").reduce(into: [:]) { all, line in
            let parts = line.split(separator: "=", maxSplits: 1, omittingEmptySubsequences: false).map(String.init)
            if parts.count == 2 { all[parts[0]] = parts[1] }
        }
    }

    init(sample: [Finding], joined sampleJoined: Bool) {
        findings = sample
        state = .current
        (names, port, accounts) = ("mac.example.com", "3389", ["ann", "bob"])
        choice = Computer(name: "mac.example.com", realm: "EXAMPLE.COM", account: "MAC-RDP")
        if sampleJoined { joined = choice }
        drivers = [.microphone: .on, .camera: .off, .passkeys: .waiting]
    }

    private func look() {
        let files = FileManager.default
        let computer = Self.lines(of: "computer")
        joined = computer["account"].map { Computer(name: computer["name"] ?? "", realm: computer["realm"] ?? "", account: $0) }
        guard files.fileExists(atPath: Self.folder + "/manager") else { return state = .missing }
        let same = ["manager", "connection", "service.sh", "Session Agent.app/Contents/MacOS/agent"].allSatisfy {
            files.contentsEqual(atPath: "\(Self.folder)/\($0)", andPath: "\(programs)/\($0)")
        }
        let own = Bundle.main.bundlePath
        let sameApp = own == Self.app || ["Contents/MacOS/Setup", "Contents/_CodeSignature/CodeResources"].allSatisfy {
            files.contentsEqual(atPath: "\(Self.app)/\($0)", andPath: "\(own)/\($0)")
        }
        state = same && sameApp ? .current : .older
    }

    private func lookForDrivers() async {
        guard let app = Bundle.main.bundleIdentifier,
              FileManager.default.fileExists(atPath: Self.app + "/Contents/Library/SystemExtensions") else { return drivers = [:] }
        let extensions = await run("/usr/bin/systemextensionsctl", ["list"]).output
        let plugIns = await run("/usr/bin/pluginkit", ["-m", "-i", app + ".passkeys"]).output
        drivers = Driver.states(extensions: extensions, plugIns: plugIns, app: app)
    }

    func install(_ driver: Driver) async {
        busy = L("正在安装驱动。macOS 问的时候，在系统设置里允许它…", "Installing the driver. Allow it in System Settings when macOS asks…")
        _ = await change(driver, "install")
        busy = nil
        await lookForDrivers()
    }

    private func change(_ driver: Driver, _ action: String) async -> Bool {
        let done = await run(Self.app + "/Contents/MacOS/Setup", ["--driver", action, driver.rawValue])
        if done.code == 2 {
            trouble = L("这台 Mac 重新启动后才生效。", "It takes effect after this Mac restarts.")
        } else if !done.worked {
            trouble = done.errors.trimmed
        }
        return done.worked || done.code == 2
    }

    /// macOS also finds passkeys in the app that was just built, which goes away at the next build.
    private func onlyInstalledPasskeys() async {
        guard Bundle.main.bundlePath != Self.app else { return }
        let inside = "/Contents/PlugIns/PasskeyProvider.appex"
        guard FileManager.default.fileExists(atPath: Self.app + inside) else { return }
        _ = await run("/usr/bin/pluginkit", ["-r", Bundle.main.bundlePath + inside])
        _ = await run("/usr/bin/pluginkit", ["-a", Self.app + inside])
    }

    func check() async {
        look()
        await lookForDrivers()
        if accounts.isEmpty {
            let list = await run("/usr/bin/dscl", [".", "-list", "/Users", "UniqueID"]).output
            accounts = list.split(separator: "\n").compactMap {
                let parts = $0.split(separator: " ")
                return parts.count == 2 && (Int(parts[1]) ?? 0) >= 500 ? String(parts[0]) : nil
            }
        }
        guard state != .missing, busy == nil else { return }
        busy = L("正在检查…", "Checking…")
        let done = await run(Self.folder + "/manager", ["check", Self.sockets, "--json"])
        busy = nil
        if let found = try? JSONDecoder().decode([Finding].self, from: Data(done.output.utf8)) {
            findings = found
        } else {
            let text = state == .older ? L("装着的版本还不会检查，请先更新", "The installed version can't check yet: update it first")
                : L("检查不了", "Can't check")
            findings = [Finding(.bad, text)]
        }
    }

    func install() async {
        var arguments = ["on", "--from", programs, "--port", port.trimmed, "--names", names.trimmed, "--kdc", kdc.trimmed,
                         "--udp", udp ? "on" : "off", "--confirm", confirm ? "on" : "off",
                         "--idle", String(idle), "--longest", String(longest),
                         "--keys", keys.sorted().joined(separator: ",")]
        // One that is installed joins without it, and nobody is disconnected.
        let account = state == .missing ? accountFile() : nil
        defer { if let account { try? FileManager.default.removeItem(at: account) } }
        if let account { arguments += ["--computer", account.path] }
        if await does(L("正在安装…", "Installing…"), programs, arguments) {
            oneTime = nil
            await onlyInstalledPasskeys()
            await lookForDrivers()
            // An update may have newer ones.
            for driver in [Driver.microphone, .camera] where drivers[driver] == .on {
                busy = L("正在更新驱动…", "Updating the drivers…")
                _ = await change(driver, "install")
            }
        }
        // The parts find each other.
        busy = L("正在启动…", "Starting…")
        try? await Task.sleep(for: .seconds(4))
        busy = nil
        await check()
    }

    func remove() async {
        // Without the app, nothing could take them out of macOS.
        for driver in [Driver.microphone, .camera] where [.on, .waiting].contains(drivers[driver]) {
            busy = L("正在移除驱动…", "Removing the drivers…")
            let removed = await change(driver, "remove")
            busy = nil
            guard removed else { return await check() }
        }
        if await does(L("正在移除…", "Removing…"), programs, ["off"]) { findings = [] }
        await check()
    }

    /// Makes the account with the rights of `admin`, and joins with it: installs the service if there is none.
    func join(_ computer: Computer, admin: String, password: String, takes: Bool) async -> Bool {
        joinsItself = true
        defer { joinsItself = false }
        prepare(computer)
        guard let new = oneTime else { return false }
        guard let said = await inDomain(computer, takes, admin, [password, new]) else {
            oneTime = nil
            return false
        }
        joinsAt = said["dc"]?.first
        defer { joinsAt = nil }
        if state == .missing { await install() } else { await join() }
        guard oneTime == nil else {
            oneTime = nil
            return false
        }
        if let held = said["held"] {
            trouble = L("已加入，但这些名字还属于别的账户，客户端登录不了。如果那个账户不再用，就重新加入，并选“移交过来”。\n\(held.joined(separator: "\n"))",
                        "Joined, but other accounts still have these names, so clients can't log on. If they aren't used any more, join again and choose to take the names.\n\(held.joined(separator: "\n"))")
        }
        return true
    }

    /// Runs domain.sh as this person, not as root. Nil if it failed; otherwise what it printed.
    private func inDomain(_ computer: Computer, _ takes: Bool, _ admin: String, _ secrets: [String]) async -> [String: [String]]? {
        busy = L("正在和域控制器通信…", "Talking to the domain controller…")
        defer { busy = nil }
        var arguments = ["--realm", computer.realm, "--admin", admin, "--account", computer.account, "--name", computer.name,
                         "--services", computer.services(names).joined(separator: ",")]
        if !kdc.trimmed.isEmpty { arguments += ["--kdc", kdc.trimmed] }
        if takes { arguments += ["--take", "yes"] }
        let done = await run("/bin/bash", [programs + "/domain.sh"] + arguments, input: secrets.map { $0 + "\n" }.joined())
        guard done.worked else {
            trouble = Self.explained(done.errors.trimmed)
            return nil
        }
        return done.output.split(separator: "\n").reduce(into: [:]) { all, line in
            let parts = line.split(separator: "=", maxSplits: 1).map(String.init)
            if parts.count == 2 { all[parts[0], default: []].append(parts[1]) }
        }
    }

    /// Makes the one-time password that the command for the domain controller has. Nil takes it back.
    func prepare(_ computer: Computer?) {
        guard let computer else { return oneTime = nil }
        if let wrong = computer.wrong { return trouble = wrong }
        choice = computer
        oneTime = randomPassword()
    }

    func join() async {
        guard let file = accountFile() else { return }
        defer { try? FileManager.default.removeItem(at: file) }
        guard await does(L("正在加入域…", "Joining the domain…"), Self.folder, ["join", file.path]) else { return }
        oneTime = nil
        // The running service has to notice.
        busy = L("正在启用…", "Turning it on…")
        try? await Task.sleep(for: .seconds(20))
        busy = nil
        await check()
    }

    /// What service.sh reads. Only this person and root can.
    private func accountFile() -> URL? {
        guard let oneTime else { return nil }
        var account = ["name": choice.name, "realm": choice.realm, "account": choice.account, "password": oneTime]
        account["kdc"] = joinsAt
        let file = FileManager.default.temporaryDirectory.appendingPathComponent(UUID().uuidString)
        guard let json = try? JSONSerialization.data(withJSONObject: account),
              FileManager.default.createFile(atPath: file.path, contents: json, attributes: [.posixPermissions: 0o600])
        else { return nil }
        return file
    }

    func add(_ account: String, _ user: String) async {
        _ = await does(L("正在添加…", "Adding…"), Self.folder, ["add", account, user.trimmed])
        await check()
    }

    /// The others who can connect. Without any, nobody could set this right from afar.
    func others(than account: String) -> Bool { findings.contains { $0.person != nil && $0.person != account } }

    func forget(_ account: String) async {
        let done = await does(L("正在移除…", "Removing…"), Self.folder, ["forget", account])
        await check()
        if done, findings.contains(where: { $0.person == account }) {
            trouble = L("\(account) 是管理员，而且 Platform SSO 把它连到了域账户，所以还能连接。要阻止，就停用这个账户，或取消它的管理员身份。",
                        "\(account) is an administrator whom Platform SSO links to a domain account, and can still connect. To prevent that, turn the account off, or make it a standard one.")
        }
    }

    func fix(_ finding: Finding) async {
        if finding.fix.first == "pair" { await pair(finding.fix) } else {
            _ = await does(L("正在修复…", "Putting it right…"), Self.folder, finding.fix)
        }
        await check()
    }

    /// macOS asks for the card's PIN meanwhile, which only that command knows.
    private func pair(_ arguments: [String]) async {
        let said = FileManager.default.temporaryDirectory.appendingPathComponent(UUID().uuidString)
        guard FileManager.default.createFile(atPath: said.path, contents: nil, attributes: [.posixPermissions: 0o600]) else { return }
        defer { try? FileManager.default.removeItem(at: said) }
        let watch = Task {
            while !Task.isCancelled {
                let text = (try? String(contentsOf: said, encoding: .utf8)) ?? ""
                pin = text.firstMatch(of: #/It is (\d+)\./#).map { String($0.1) }
                try? await Task.sleep(for: .milliseconds(300))
            }
        }
        _ = await does(L("正在制作登录卡…", "Making the login card…"), Self.folder, arguments, output: said)
        watch.cancel()
        pin = nil
    }

    /// Runs service.sh as root. macOS asks for an administrator first.
    private func does(_ what: String, _ folder: String, _ arguments: [String], output: URL? = nil) async -> Bool {
        busy = what
        defer { busy = nil }
        var command = (["/bin/bash", folder + "/service.sh"] + arguments).map(quoted).joined(separator: " ")
        if let output { command += " >> " + quoted(output.path) }
        let script = """
            on run argv
            do shell script (item 1 of argv) with prompt (item 2 of argv) with administrator privileges
            end run
            """
        let prompt = L("macOS RDP Server 要修改这台 Mac 的远程桌面服务。", "macOS RDP Server wants to change this Mac's remote desktop service.")
        let done = await run("/usr/bin/osascript", ["-e", script, command, prompt])
        // -128 is Cancel.
        if !done.worked, !done.errors.contains("(-128)") { trouble = Self.explained(done.errors.trimmed) }
        return done.worked
    }

    private static func explained(_ errors: String) -> String {
        // As ../domain.sh says it.
        if errors.contains("can't log on as") {
            return L("域不接受这个账户或密码。", "The domain doesn't take this account or password.") + "\n\n" + errors
        }
        if errors.contains("nsufficient access") {
            return L("这个账户没有权限这样做。用一个能把电脑加入域的账户。",
                     "This account may not do that. Use one that may add computers to the domain.") + "\n\n" + errors
        }
        if errors.contains("is another computer's") {
            return L("域里已有另一台电脑叫这个名字。换一个账户名。", "Another computer in the domain has this name. Choose another account name.")
                + "\n\n" + errors
        }
        // As connection/src/computer.rs says it.
        if errors.contains("the domain refuses") {
            return L("域里没有这个账户，或者密码不对。先在域控制器上运行那条命令；刚运行过的话，等几分钟再试。",
                     "The domain doesn't have the account, or not with this password. Run the command on the domain controller first; if you just did, try again in a few minutes.")
                + "\n\n" + errors
        }
        if errors.contains("no domain controller answers") {
            return L("找不到域控制器。检查域的名字、网络和这台 Mac 的 DNS 服务器。",
                     "No domain controller answers. Check the domain's name, the network, and the DNS server of this Mac.") + "\n\n" + errors
        }
        return errors
    }
}

/// For a shell.
private func quoted(_ text: String) -> String { "'" + text.replacingOccurrences(of: "'", with: "'\\''") + "'" }

extension String {
    var trimmed: String { trimmingCharacters(in: .whitespacesAndNewlines) }
}
