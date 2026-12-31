import Foundation

/// As the manager says it (link/src/check.rs).
struct Finding: Decodable, Identifiable {
    struct Text: Decodable {
        let zh: String
        let en: String
        var here: String { L(zh, en) }
    }

    let level: Sign.Level
    let what: Text
    let more: Text?
    /// The arguments of service.sh that put it right.
    let fix: [String]
    /// The Mac account that this says can connect, if it is one. Older services don't say it.
    var person: String?
    var id: String { what.en }
    var isAboutPerson: Bool { person != nil || ["pair", "allow", "add", "password"].contains(fix.first) }
}

extension Finding {
    init(_ level: Sign.Level, _ what: String, more: String? = nil, fix: [String] = [], person: String? = nil) {
        self.init(level: level, what: Text(zh: what, en: what), more: more.map { Text(zh: $0, en: $0) }, fix: fix, person: person)
    }
}

@MainActor
final class Service: ObservableObject {
    private static let folder = Installed.service
    private static let sockets = "/var/run/io.github.misaka-20002.macos-rdp-server"

    enum State { case missing, older, current }

    @Published private(set) var state = State.missing
    @Published private(set) var findings: [Finding] = []
    /// What is being done right now.
    @Published private(set) var busy: String?
    /// The findings are being looked for, which takes a while without a domain controller. Nothing has to wait for that.
    @Published private(set) var checks = false
    private var lastCheck: Task<Void, Never>?
    @Published var trouble: String?
    /// Of the login card that is being made.
    @Published private(set) var pin: String?
    @Published var names = ""
    @Published var kdc = ""
    @Published var port = "3389"
    /// People log on with remote passwords, and not with a domain.
    @Published var local = false
    /// What is installed.
    @Published private(set) var usesLocal = false
    /// One that somebody chose, instead of one that this Mac signs itself.
    @Published private(set) var usesCertificate = false
    /// `local` is only what is chosen on its page, until the change is made there.
    var isLocal: Bool { state == .missing ? local : usesLocal }
    /// The accounts that have a remote password.
    @Published private(set) var withPassword: [String] = []
    @Published var udp = false
    /// Minutes, or 0 for never.
    @Published var idle = 0
    @Published var longest = 0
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
        local = settings["logon"] == "local"
        udp = settings["udp"] == "on"
        idle = settings["idle"].flatMap(Int.init) ?? 0
        longest = settings["longest"].flatMap(Int.init) ?? 0
    }

    /// What service.sh wrote, one name=value a line.
    private static func lines(of file: String) -> [String: String] {
        let text = (try? String(contentsOfFile: "\(folder)/\(file)", encoding: .utf8)) ?? ""
        return text.split(separator: "\n").reduce(into: [:]) { all, line in
            let parts = line.split(separator: "=", maxSplits: 1, omittingEmptySubsequences: false).map(String.init)
            if parts.count == 2 { all[parts[0]] = parts[1] }
        }
    }

    init(sample: [Finding], state sampleState: State, local: Bool = false) {
        findings = sample
        state = sampleState
        (self.local, usesLocal, withPassword) = (local, local && state != .missing, local ? ["ann"] : [])
        guard state != .missing else { return }
        (names, port, accounts) = ("mac.example.com", "3389", ["ann", "bob"])
        choice = Computer(name: "mac.example.com", realm: "EXAMPLE.COM", account: "MAC-RDP")
        joined = choice
        drivers = [.microphone: .on, .camera: .off]
    }

    private func look() {
        let files = FileManager.default
        let computer = Self.lines(of: "computer")
        joined = computer["account"].map { Computer(name: computer["name"] ?? "", realm: computer["realm"] ?? "", account: $0) }
        let settings = Self.lines(of: "settings")
        usesLocal = settings["logon"] == "local"
        usesCertificate = !(settings["certificate"] ?? "").isEmpty
        withPassword = ((try? String(contentsOfFile: Self.folder + "/passwords", encoding: .utf8)) ?? "").split(separator: "\n").map(String.init)
        guard files.fileExists(atPath: Self.folder + "/manager") else { return state = .missing }
        let same = ["manager", "connection", "service.sh", "Session Agent.app/Contents/MacOS/agent"].allSatisfy {
            files.contentsEqual(atPath: "\(Self.folder)/\($0)", andPath: "\(programs)/\($0)")
        }
        // CodeResources has everything else in the app.
        let sameApps = [(Installed.console, Bundle.main.bundlePath, "Console"), (Installed.app, programs + "/macOS RDP.app", "RDP")]
            .allSatisfy { there, here, program in
                ["MacOS/" + program, "_CodeSignature/CodeResources"].allSatisfy {
                    files.contentsEqual(atPath: "\(there)/Contents/\($0)", andPath: "\(here)/Contents/\($0)")
                }
            }
        state = same && sameApps ? .current : .older
    }

    private func lookForDrivers() async {
        guard let app = Bundle(path: Installed.app)?.bundleIdentifier,
              FileManager.default.fileExists(atPath: Installed.app + "/Contents/Library/SystemExtensions") else { return drivers = [:] }
        drivers = Driver.states(await run("/usr/bin/systemextensionsctl", ["list"]).output, app: app)
    }

    func install(_ driver: Driver) async {
        busy = L("正在安装驱动。macOS 问的时候，在系统设置里允许它…", "Installing the driver. Allow it in System Settings when macOS asks…")
        _ = await change(driver, "install")
        busy = nil
        await lookForDrivers()
    }

    private func change(_ driver: Driver, _ action: String) async -> Bool {
        let done = await run(Installed.app + "/Contents/MacOS/RDP", ["--driver", action, driver.rawValue])
        if done.code == 2 {
            trouble = L("这台 Mac 重新启动后才生效。", "It takes effect after this Mac restarts.")
        } else if !done.worked {
            trouble = done.errors.trimmed
        }
        return done.worked || done.code == 2
    }

    /// macOS may also find the passkeys in the copy of the app that each console has inside.
    private func onlyInstalledPasskeys() async {
        guard FileManager.default.fileExists(atPath: Installed.app + Installed.passkeys) else { return }
        for console in Set([Bundle.main.bundlePath, Installed.console]) {
            _ = await run("/usr/bin/pluginkit", ["-r", console + "/Contents/Resources/service/macOS RDP.app" + Installed.passkeys])
        }
        _ = await run("/usr/bin/pluginkit", ["-a", Installed.app + Installed.passkeys])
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
        guard state != .missing else { return }
        // Whoever has just changed something wants to know how it is after that.
        let check = Task { [lastCheck] in
            await lastCheck?.value
            await find()
        }
        lastCheck = check
        await check.value
    }

    private func find() async {
        checks = true
        defer { checks = false }
        let done = await run(Self.folder + "/manager", ["check", Self.sockets, "--json"])
        if let found = try? JSONDecoder().decode([Finding].self, from: Data(done.output.utf8)) {
            findings = found
        } else {
            let text = state == .older ? L("装着的版本还不会检查，请先更新", "The installed version can't check yet: update it first")
                : L("检查不了", "Can't check")
            findings = [Finding(.bad, text)]
        }
    }

    /// `also` are more options of service.sh.
    @discardableResult
    func install(changingLogon: Bool = false, also: [String] = []) async -> Bool {
        let local = changingLogon ? local : isLocal
        var arguments = ["on", "--from", programs, "--port", port.trimmed, "--names", names.trimmed, "--kdc", kdc.trimmed,
                         "--logon", local ? "local" : "domain",
                         "--udp", udp ? "on" : "off",
                         "--idle", String(idle), "--longest", String(longest)] + also
        // One that is installed joins without it, and nobody is disconnected.
        let account = state == .missing && !local ? accountFile() : nil
        defer { if let account { try? FileManager.default.removeItem(at: account) } }
        if let account { arguments += ["--computer", account.path] }
        let done = await does(L("正在安装…", "Installing…"), programs, arguments)
        if done {
            oneTime = nil
            await onlyInstalledPasskeys()
            await lookForDrivers()
            // An update may have newer ones.
            for driver in Driver.allCases where drivers[driver] == .on {
                busy = L("正在更新驱动…", "Updating the drivers…")
                _ = await change(driver, "install")
            }
        }
        // The parts find each other.
        busy = L("正在启动…", "Starting…")
        try? await Task.sleep(for: .seconds(4))
        busy = nil
        await check()
        return done
    }

    /// Only this person and root can read it.
    func privateFile(_ contents: Data) -> URL? {
        let file = FileManager.default.temporaryDirectory.appendingPathComponent(UUID().uuidString)
        return FileManager.default.createFile(atPath: file.path, contents: contents, attributes: [.posixPermissions: 0o600]) ? file : nil
    }

    func remove() async {
        // Without the app, nothing could take them out of macOS.
        for driver in Driver.allCases where [.on, .waiting].contains(drivers[driver]) {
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

    /// What service.sh reads.
    private func accountFile() -> URL? {
        guard let oneTime else { return nil }
        var account = ["name": choice.name, "realm": choice.realm, "account": choice.account, "password": oneTime]
        account["kdc"] = joinsAt
        return (try? JSONSerialization.data(withJSONObject: account)).flatMap(privateFile)
    }

    func add(_ account: String, _ user: String) async {
        _ = await does(L("正在添加…", "Adding…"), Self.folder, ["add", account, user.trimmed])
        await check()
    }

    /// Gives the account a remote password, and lets it log on.
    func add(_ account: String, password: String) async -> Bool {
        guard let file = privateFile(Data(password.utf8)) else { return false }
        defer { try? FileManager.default.removeItem(at: file) }
        let done = await does(L("正在设置远程密码…", "Setting the remote password…"), Self.folder, ["password", account, file.path])
        await check()
        return done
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
        guard let said = privateFile(Data()) else { return }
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

    /// Runs service.sh as root, once an administrator has agreed in macOS's window.
    func does(_ what: String, _ folder: String, _ arguments: [String], output: URL? = nil) async -> Bool {
        busy = what
        defer { busy = nil }
        let why = L("macOS RDP 要修改这台 Mac 的远程桌面服务。", "macOS RDP wants to change this Mac's remote desktop service.")
        let command = ["/bin/bash", folder + "/service.sh"] + arguments
        guard let done = await Administrator.run(command, output: output, why: why) else { return false }
        if !done.worked { trouble = Self.explained(done.errors.trimmed) }
        return done.worked
    }

    private static func explained(_ errors: String) -> String {
        if let known = explainedCertificate(errors) { return known }
        // As ../service.sh says it.
        if errors.contains("give yourself a remote password first") {
            return L("换了以后没有人能登录。先给自己设置远程密码。", "Nobody could log on after that. Give yourself a remote password first.")
        }
        if errors.contains("add your domain account first") {
            return L("换了以后没有人能登录。先加上自己的域账户。", "Nobody could log on after that. Add your domain account first.")
        }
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
