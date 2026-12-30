import SwiftUI

struct SetupView: View {
    @ObservedObject var service: Service
    @State private var account = ""
    @State private var user = ""
    @State private var asksToRemove = false
    /// The account that is to be forgotten.
    @State private var forgets: String?

    var body: some View {
        Form {
            if service.state != .missing { checks }
            if service.state != .older { ComputerSection(service: service) }
            settings
            if service.state != .missing { people }
            if !service.drivers.isEmpty { drivers }
        }
        .formStyle(.grouped)
        .disabled(service.busy != nil)
        .safeAreaInset(edge: .bottom) { progress }
        .alert(L("没有成功", "It didn't work"), isPresented: Binding(get: { service.trouble != nil }, set: { _ in service.trouble = nil })) {
        } message: {
            Text(service.trouble ?? "")
        }
        .confirmationDialog(L("从这台 Mac 移除远程桌面服务？", "Remove the remote desktop service from this Mac?"), isPresented: $asksToRemove) {
            Button(L("移除", "Remove"), role: .destructive) { Task { await service.remove() } }
        } message: {
            Text(L("所有人都会断开。用户名单、证书和计算机账户的密码也会删除，日志会留下。",
                   "Everyone is disconnected. The list of users, the certificate and the password of the computer account go too; the logs stay."))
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

    private var checks: some View {
        Section {
            ForEach(service.findings) { finding in
                HStack(alignment: .firstTextBaseline) {
                    sign(finding.level)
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
                    if !finding.fix.isEmpty {
                        Button(finding.fix.first == "pair" ? L("制作登录卡…", "Make Card…") : L("修复…", "Fix…")) {
                            Task { await service.fix(finding) }
                        }
                    }
                }
            }
        } header: {
            HStack {
                Text(L("检查", "Check"))
                Spacer()
                Button(L("重新检查", "Check Again")) { Task { await service.check() } }
            }
        }
    }

    private func sign(_ level: Finding.Level) -> some View {
        switch level {
        case .good: Image(systemName: "checkmark.circle.fill").foregroundStyle(.green)
        case .note: Image(systemName: "exclamationmark.triangle.fill").foregroundStyle(.yellow)
        case .bad: Image(systemName: "xmark.circle.fill").foregroundStyle(.red)
        }
    }

    private var settings: some View {
        Section {
            TextField(L("客户端用的名字", "Names for clients"), text: $service.names, prompt: Text("mac.example.com"))
            TextField(L("端口", "Port"), text: $service.port)
            TextField(L("域控制器", "Domain controller"), text: $service.kdc, prompt: Text(L("自动查找", "Found automatically")))
            Toggle(isOn: $service.udp) {
                Text(L("画面走 UDP（试验）", "Pictures over UDP (trial)"))
                Text(L("网络丢包时更流畅，用同一个端口。走不通时自动退回 TCP。",
                       "Smoother when the network loses packets, on the same port. Goes back to TCP if nothing gets through."))
            }
            Toggle(isOn: $service.confirm) {
                Text(L("管理员确认不用输入密码（试验）", "Administrators confirm without a password (trial)"))
                Text(L("macOS 要管理员密码时，远程的人看到“允许 / 不允许”，由登录卡代替密码。只对有登录卡的管理员有效。",
                       "When macOS wants an administrator's password, the person who is connected sees Allow and Don't Allow, and the login card stands in for the password. Only for administrators with a login card."))
            }
            keys
            limits
            HStack {
                if service.state != .missing {
                    Button(L("移除…", "Remove…"), role: .destructive) { asksToRemove = true }
                }
                Spacer()
                Button(action) { Task { await service.install() } }.buttonStyle(.borderedProminent)
            }
        } header: {
            Text(L("服务", "Service"))
        } footer: {
            Text(L("安装或更新会断开正在用的人，他们的程序不会关闭。更新后 10 分钟内没有人连进桌面，就自动换回原来的版本。",
                   "Installing or updating disconnects whoever is connected. Their programs keep running. If nobody gets to a desktop within 10 minutes of an update, the version from before comes back."))
        }
    }

    @ViewBuilder private var keys: some View {
        key("map-ctrl-to-cmd", L("Ctrl 组合键当作 ⌘ 用", "Ctrl shortcuts act as ⌘"),
            L("例如 Ctrl+C、Ctrl+V。终端里除外。", "Such as Ctrl+C and Ctrl+V, except in terminals."))
        key("windows-shortcuts", L("Windows 快捷键", "Windows shortcuts"),
            L("Win 聚焦搜索，Win+E 访达，Win+Shift+S 截图，Win+空格 换输入法，Ctrl+Alt+L 锁屏。",
              "Win: Spotlight. Win+E: Finder. Win+Shift+S: screenshot. Win+Space: input source. Ctrl+Alt+L: lock."))
        DisclosureGroup(L("更多按键和滚轮", "More keys and the wheel")) {
            key("alt-tab-switch", L("Alt+Tab 切换应用", "Alt+Tab switches apps"), L("和 ⌘Tab 一样。", "Like ⌘Tab."))
            key("alt-backtick-switch", L("Alt+` 切换窗口", "Alt+` switches windows"), L("和 ⌘` 一样。", "Like ⌘`."))
            key("unminimize-on-switch", L("切换时还原最小化的窗口", "Switching restores minimized windows"), L("和 Windows 一样。", "As on Windows."))
            key("alt-space-spotlight", L("Alt+空格 打开聚焦搜索", "Alt+Space opens Spotlight"), L("和 ⌘空格 一样。", "Like ⌘Space."))
            key("alt-q-quit", L("Alt+Q 退出应用", "Alt+Q quits the app"), L("和 ⌘Q 一样。", "Like ⌘Q."))
            key("reverse-scroll", L("反转滚轮方向", "Reverse the wheel"), L("滚轮的方向和 Windows 相反时打开。", "If the wheel turns the wrong way for you."))
        }
    }

    @ViewBuilder private var limits: some View {
        minutes($service.idle, L("空闲多久后断开", "Disconnect when idle for"))
        minutes($service.longest, L("每次最多连接", "Longest connection"))
    }

    private func key(_ option: String, _ what: String, _ more: String) -> some View {
        Toggle(isOn: Binding(get: { service.keys.contains(option) },
                             set: { if $0 { service.keys.insert(option) } else { service.keys.remove(option) } })) {
            Text(what)
            Text(more)
        }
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

    private var action: String {
        switch service.state {
        case .missing: L("安装…", "Install…")
        case .older: L("更新…", "Update…")
        case .current: L("应用设置…", "Apply…")
        }
    }

    private var people: some View {
        Section {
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
        } header: {
            Text(L("允许别人连接", "Let someone connect"))
        }
    }

    private var drivers: some View {
        Section {
            ForEach(Driver.allCases, id: \.self) { driver in
                LabeledContent(driver.name) {
                    switch service.drivers[driver] ?? .off {
                    case .on: sign(.good)
                    case .waiting: Button(L("打开系统设置", "Open System Settings")) { NSWorkspace.shared.open(driver.settings) }
                    case .off: Button(L("安装…", "Install…")) { Task { await service.install(driver) } }
                    }
                }
            }
        } header: {
            Text(L("设备", "Devices"))
        } footer: {
            Text(L("触摸屏不用安装。通行密钥在系统设置的“自动填充与密码”里打开，每个账户各开一次。",
                   "The touch screen needs no installation. Passkeys are turned on under AutoFill & Passwords in System Settings, once in each account."))
        }
    }

    @ViewBuilder private var progress: some View {
        if let busy = service.busy {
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
