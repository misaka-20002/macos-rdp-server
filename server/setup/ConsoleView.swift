import SwiftUI

struct ConsoleView: View {
    enum Page: String, CaseIterable, Identifiable {
        case status, people, service, logon, devices

        var id: Self { self }

        var name: String {
            switch self {
            case .status: L("状态", "Status")
            case .people: L("用户", "Users")
            case .service: L("服务", "Service")
            case .logon: L("登录", "Logon")
            case .devices: L("设备", "Devices")
            }
        }

        var symbol: String {
            switch self {
            case .status: "checkmark.seal"
            case .people: "person.2"
            case .service: "gearshape"
            case .logon: "key"
            case .devices: "camera"
            }
        }
    }

    @ObservedObject var service: Service
    @State private var page: Page?
    @State private var account = ""
    @State private var user = ""
    @State private var asksToRemove = false
    /// The account that is to be forgotten.
    @State private var forgets: String?

    init(service: Service, page: Page = .status) {
        self.service = service
        _page = State(initialValue: page)
    }

    var body: some View {
        NavigationSplitView {
            List(Page.allCases, selection: $page) { page in
                Label(page.name, systemImage: page.symbol).badge(count(on: page)).tag(page)
            }
            .navigationSplitViewColumnWidth(min: 160, ideal: 180, max: 220)
        } detail: {
            Form { content }
                .formStyle(.grouped)
                .disabled(service.busy != nil)
                .safeAreaInset(edge: .bottom) { progress }
                .toolbar {
                    Button { Task { await service.check() } } label: { Label(L("重新检查", "Check Again"), systemImage: "arrow.clockwise") }
                        .help(L("重新检查", "Check Again"))
                        .disabled(service.busy != nil || service.checks)
                }
        }
        .frame(minWidth: 680, minHeight: 440)
        .sheet(item: $service.asks) { asks in
            AdministratorSheet(asks: asks) { service.asks = nil }.onDisappear { asks.say(nil) }
        }
        .alert(L("没有成功", "It didn't work"), isPresented: Binding(get: { service.trouble != nil }, set: { _ in service.trouble = nil })) {
        } message: {
            Text(service.trouble ?? "")
        }
        .confirmationDialog(L("从这台 Mac 移除远程桌面服务？", "Remove the remote desktop service from this Mac?"), isPresented: $asksToRemove) {
            Button(L("移除", "Remove"), role: .destructive) { Task { await service.remove() } }
        } message: {
            Text(L("所有人都会断开，两个应用也会删除。用户名单、证书和计算机账户的密码也会删除，日志会留下。",
                   "Everyone is disconnected, and both apps are deleted. The list of users, the certificate and the password of the computer account go too; the logs stay."))
        }
        .confirmationDialog(L("不再允许 \(forgets ?? "") 连接？", "Stop \(forgets ?? "") from connecting?"), isPresented: asksToForget,
                            presenting: forgets) { person in
            Button(L("不再允许", "Remove"), role: .destructive) { Task { await service.forget(person) } }
        } message: { _ in
            Text(L("它的登录卡也会删除。Mac 账户和文件都不动。现在已经连着的不会断开。",
                   "Its login card goes too. The Mac account and its files stay. If it is connected right now, it stays so until it leaves."))
        }
    }

    private var asksToForget: Binding<Bool> { Binding(get: { forgets != nil }, set: { if !$0 { forgets = nil } }) }

    @ViewBuilder private var content: some View {
        switch page ?? .status {
        case .status: status
        case .people: people
        case .service: settings
        case .logon: logon
        case .devices: devices
        }
    }

    /// How many things need a look there.
    private func count(on page: Page) -> Int {
        switch page {
        case .status: service.findings.filter { !$0.isAboutPerson && $0.level != .good }.count
        case .people: service.findings.filter { $0.isAboutPerson && $0.level != .good }.count
        default: 0
        }
    }

    // MARK: Status

    @ViewBuilder private var status: some View {
        switch service.state {
        case .missing:
            Section {
                step(1, L("在“服务”里填客户端用的名字", "Enter the names for clients under Service"), .service)
                step(2, L("在“登录”里选登录方式，同时安装服务", "Choose how people log on under Logon, which installs the service too"), .logon)
                step(3, L("在“用户”里加上可以连接的人", "Add the people who may connect under Users"), .people)
            } header: {
                Text(L("这台 Mac 还没有安装远程桌面服务", "The remote desktop service isn't installed on this Mac"))
            }
        case .older:
            Section {
                HStack {
                    Image(systemName: "arrow.down.circle.fill").foregroundStyle(.blue)
                    Text(L("这个控制台带有别的版本的服务", "This console has another version of the service"))
                    Spacer()
                    Button(L("更新…", "Update…")) { Task { await service.install() } }.buttonStyle(.borderedProminent)
                }
            } footer: {
                Text(ConsoleView.disconnects)
            }
        case .current:
            EmptyView()
        }
        if service.state != .missing {
            Section(L("检查", "Check")) { ForEach(service.findings.filter { !$0.isAboutPerson }) { row($0) } }
        }
    }

    private func step(_ number: Int, _ what: String, _ to: Page) -> some View {
        HStack {
            Image(systemName: "\(number).circle.fill").foregroundStyle(.blue)
            Text(what)
            Spacer()
            Button(to.name) { page = to }.disabled(to == .people)
        }
    }

    private func row(_ finding: Finding) -> some View {
        HStack(alignment: .firstTextBaseline) {
            Sign(level: finding.level)
            VStack(alignment: .leading, spacing: 2) {
                Text(finding.what.here)
                if let more = finding.more {
                    Text(more.here).font(.callout).foregroundStyle(.secondary).textSelection(.enabled)
                }
            }
            Spacer()
            if let person = finding.person, service.others(than: person) {
                Button(L("不再允许…", "Remove…")) { forgets = person }
            }
            if finding.fix.first == "password" {
                Button(L("设置密码", "Set Password")) { account = finding.fix.last ?? "" }
            } else if !finding.fix.isEmpty {
                Button(finding.fix.first == "pair" ? L("制作登录卡…", "Make Card…") : L("修复…", "Fix…")) {
                    Task { await service.fix(finding) }
                }
            }
        }
    }

    // MARK: Users

    @ViewBuilder private var people: some View {
        if service.state == .missing { missing } else {
            let known = service.findings.filter(\.isAboutPerson)
            if !known.isEmpty { Section(L("可以连接的人", "Who can connect")) { ForEach(known) { row($0) } } }
            if service.isLocal { PasswordSection(service: service, account: $account) } else { domainAccount }
        }
    }

    private var domainAccount: some View {
        Section(L("允许别人连接", "Let someone connect")) {
            Picker(L("Mac 账户", "Mac account"), selection: $account) {
                Text(L("请选择", "Choose")).tag("")
                ForEach(service.accounts, id: \.self) { Text($0).tag($0) }
            }
            TextField(L("域账户", "Domain account"), text: $user, prompt: Text(verbatim: "someone@EXAMPLE.COM"))
            HStack {
                Spacer()
                Button(L("添加…", "Add…")) { Task { await service.add(account, user); (account, user) = ("", "") } }
                    .disabled(account.isEmpty || user.trimmed.isEmpty)
            }
        }
    }

    private var missing: some View {
        Section { Text(L("先安装服务。", "Install the service first.")).foregroundStyle(.secondary) }
    }

    // MARK: Service

    @ViewBuilder private var settings: some View {
        Section(L("连接", "Connections")) {
            TextField(L("客户端用的名字", "Names for clients"), text: $service.names, prompt: Text(verbatim: "mac.example.com"))
            TextField(L("端口", "Port"), text: $service.port)
            if !service.isLocal || !service.local {
                TextField(L("域控制器", "Domain controller"), text: $service.kdc, prompt: Text(L("自动查找", "Found automatically")))
            }
            Toggle(isOn: $service.udp) {
                Text(L("画面走 UDP（试验）", "Pictures over UDP (trial)"))
                Text(L("网络丢包时更流畅，用同一个端口。走不通时自动退回 TCP。",
                       "Smoother when the network loses packets, on the same port. Goes back to TCP if nothing gets through."))
            }
        }
        Section(L("时间限制", "Time limits")) {
            minutes($service.idle, L("空闲多久后断开", "Disconnect when idle for"))
            minutes($service.longest, L("每次最多连接", "Longest connection"))
        }
        if service.state == .current { CertificateSection(service: service) }
        Section {
            if service.state == .missing {
                HStack {
                    Text(L("接着在“登录”里选登录方式并安装。", "Then choose how people log on, and install, under Logon."))
                    Spacer()
                    Button(ConsoleView.Page.logon.name) { page = .logon }
                }
            } else {
                HStack {
                    Button(L("移除…", "Remove…"), role: .destructive) { asksToRemove = true }
                    Spacer()
                    Button(service.state == .older ? L("更新…", "Update…") : L("应用设置…", "Apply…")) { Task { await service.install() } }
                        .buttonStyle(.borderedProminent)
                }
            }
        } footer: {
            if service.state != .missing { Text(ConsoleView.disconnects) }
        }
    }

    static var disconnects: String {
        L("更新或应用设置会断开正在用的人，他们的程序不会关闭。10 分钟内没有人连进桌面，就自动换回原来的版本和设置。",
          "Updating or applying disconnects whoever is connected. Their programs keep running. If nobody gets to a desktop within 10 minutes, the version and settings from before come back.")
    }

    /// Also what service.sh was told in the Terminal.
    private func minutes(_ value: Binding<Int>, _ what: String) -> some View {
        Picker(what, selection: value) {
            Text(L("不限", "No limit")).tag(0)
            ForEach(Set([15, 30, 60, 120, 240, 480, value.wrappedValue]).subtracting([0]).sorted(), id: \.self) { minutes in
                Text(minutes % 60 == 0 ? L("\(minutes / 60) 小时", "\(minutes / 60) h") : L("\(minutes) 分钟", "\(minutes) min")).tag(minutes)
            }
        }
    }

    // MARK: Logon

    @ViewBuilder private var logon: some View {
        if service.state == .older {
            Section { Text(L("先更新服务。", "Update the service first.")).foregroundStyle(.secondary) }
        } else {
            Section {
                Toggle(isOn: $service.local) {
                    Text(L("本地认证", "Local logon"))
                    Text(L("不用域：每个人用 Mac 账户名和一个单独的远程密码登录（NTLM）。关闭时，用 Active Directory 的域账户登录（Kerberos），更安全。",
                           "Without a domain: people log on with the name of their Mac account and a remote password of their own (NTLM). When it is off, they use their accounts in Active Directory (Kerberos), which is safer."))
                }
            }
            if !service.local {
                ComputerSection(service: service)
                // Before the change, or nobody could log on after it.
                if service.state != .missing, service.usesLocal { domainAccount }
            } else if service.state != .missing {
                PasswordSection(service: service, account: $account)
            }
            changeLogon
        }
    }

    /// The other way to log on takes effect only here, because it disconnects people.
    @ViewBuilder private var changeLogon: some View {
        if service.state == .missing, service.local {
            Section {
                HStack {
                    Text(L("装好后，在“用户”里给每个人设置远程密码。", "Then give everyone a remote password under Users."))
                    Spacer()
                    Button(L("安装…", "Install…")) { Task { await service.install() } }.buttonStyle(.borderedProminent)
                }
            }
        } else if service.state != .missing, service.local != service.usesLocal {
            Section {
                HStack {
                    if service.local, service.withPassword.isEmpty {
                        Text(L("先给自己设置远程密码。", "Give yourself a remote password first."))
                    } else if !service.local, service.joined == nil {
                        Text(L("先加入域。", "Join the domain first."))
                    } else if !service.local {
                        Text(L("先加上自己的域账户。", "Add your own domain account first."))
                    }
                    Spacer()
                    Button(L("换成这种登录方式…", "Change to This Logon…")) { Task { await service.install(changingLogon: true) } }
                        .buttonStyle(.borderedProminent)
                        .disabled(service.local ? service.withPassword.isEmpty : service.joined == nil)
                }
            } footer: {
                Text(L("换了以后，原来的登录方式就不能用了。", "The other way to log on stops working then.") + ConsoleView.disconnects)
            }
        }
    }

    // MARK: Devices

    @ViewBuilder private var devices: some View {
        Section {
            if service.drivers.isEmpty {
                Text(notThere).foregroundStyle(.secondary)
            }
            ForEach(Driver.allCases.filter { service.drivers[$0] != nil }, id: \.self) { driver in
                LabeledContent(driver.name) {
                    switch service.drivers[driver] ?? .off {
                    case .on: Sign(level: .good)
                    case .waiting: Button(L("打开系统设置", "Open System Settings")) { NSWorkspace.shared.open(Driver.settings) }
                    case .off: Button(L("安装…", "Install…")) { Task { await service.install(driver) } }
                    }
                }
            }
        } header: {
            Text(L("这台 Mac 的驱动", "Drivers of this Mac"))
        } footer: {
            Text(L("触摸屏不用安装。通行密钥由每个人在“macOS RDP”里打开。",
                   "The touch screen needs no installation. Each person turns on passkeys in macOS RDP."))
        }
    }

    private var notThere: String {
        switch service.state {
        case .missing: L("先安装服务。", "Install the service first.")
        case .older: L("先更新服务。", "Update the service first.")
        case .current: L("这个版本没有带驱动。", "This version was built without the drivers.")
        }
    }

    @ViewBuilder private var progress: some View {
        if let busy = service.busy ?? (service.checks ? L("正在检查…", "Checking…") : nil) {
            HStack {
                ProgressView().controlSize(.small)
                if let pin = service.pin {
                    Text(L("macOS 要 PIN 时输入 \(pin)", "Type \(pin) when macOS asks for a PIN")).font(.headline).textSelection(.enabled)
                } else {
                    Text(busy)
                }
                Spacer()
            }
            .padding(12)
            .background(.bar)
        }
    }
}
