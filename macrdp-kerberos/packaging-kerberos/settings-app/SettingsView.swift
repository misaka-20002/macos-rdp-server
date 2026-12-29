import SwiftUI

/// Chinese or English, as the Mac is set.
func L(_ chinese: String, _ english: String) -> String {
    Locale.preferredLanguages.first?.hasPrefix("zh") == true ? chinese : english
}

/// Where System Settings lists the programs that may use the keyboard and mouse.
/// macOS 27 renamed Accessibility, and 27.3 moved programs like this one to a list of its own.
private let controlPane: String = {
    let version = ProcessInfo.processInfo.operatingSystemVersion
    switch (version.majorVersion, version.minorVersion) {
    case (..<27, _): return L("辅助功能", "Accessibility")
    case (27, ..<3): return "Device Control & Data Access"
    default: return "System & App Protection Override"
    }
}()

private enum Pane { case extensions, screen, accessibility, network }

private func open(_ pane: Pane) {
    let privacy = "x-apple.systempreferences:com.apple.preference.security?Privacy_"
    let address = switch pane {
    case .extensions: "x-apple.systempreferences:com.apple.LoginItems-Settings.extension"
    case .screen: privacy + "ScreenCapture"
    case .accessibility: privacy + "Accessibility"
    case .network: privacy + "LocalNetwork"
    }
    NSWorkspace.shared.open(URL(string: address)!)
}

struct SettingsView: View {
    @ObservedObject var server: Server
    @State private var question: Question?
    @State private var message: String?
    @State private var checking = false
    @State private var update: (version: String, page: URL)?

    enum Question { case apply, restart, stop }

    var body: some View {
        VStack(spacing: 0) {
            Form {
                if !server.managed.isEmpty {
                    Label(L("灰色的设置由你的组织管理。", "Your organization manages the settings that are greyed out."), systemImage: "building.2")
                }
                status
                signIn
                display
                input
                devices
                if PlugIn.included { plugIns }
                permissions
            }
            .formStyle(.grouped)
            .disabled(server.busy)
            Divider()
            footer.padding(12)
        }
        .frame(minWidth: 560, idealWidth: 560, minHeight: 480, idealHeight: 720)
        .alert(title, isPresented: Binding(get: { question != nil }, set: { if !$0 { question = nil } }),
               presenting: question) { question in
            Button(question == .stop ? L("停止", "Stop") : L("重启", "Restart"),
                   role: question == .stop ? .destructive : nil) { act(question) }
            Button(L("取消", "Cancel"), role: .cancel) {}
        } message: { question in
            Text(question == .stop
                ? L("远程连接会断开。如果你现在是远程操作，之后要到这台 Mac 前面才能再启动。",
                    "Remote connections end. If you are connected remotely, you need to be at this Mac to start it again.")
                : L("远程连接会断开几秒，之后可以重新连接。新设置启动不了时，会自动换回原来的设置。",
                    "Remote connections drop for a few seconds; then connect again. If the server doesn't start with the new settings, the previous ones come back.")
                + (question == .apply && server.signInChanged
                    ? L("你改了登录验证：10 分钟内没有人用新设置登录成功，也会自动换回。",
                        " You changed how people sign in: if nobody signs in with the new settings within 10 minutes, the previous ones come back too.")
                    : ""))
        }
        .alert(message ?? "", isPresented: Binding(get: { message != nil }, set: { if !$0 { message = nil } })) {}
        .alert(L("有新版本 \(update?.version ?? "")", "Version \(update?.version ?? "") is available"),
               isPresented: Binding(get: { update != nil }, set: { if !$0 { update = nil } }), presenting: update) { update in
            Button(L("打开下载页", "Open Download Page")) { NSWorkspace.shared.open(update.page) }
            Button(L("取消", "Cancel"), role: .cancel) {}
        } message: { _ in
            Text(L("安装会替换这个 app，设置会保留。", "Installing it replaces this app and keeps its settings."))
        }
    }

    private var title: String {
        question == .stop ? L("停止服务器？", "Stop the server?") : L("重启服务器？", "Restart the server?")
    }

    private func act(_ question: Question) {
        Task {
            let outcome: Server.Outcome
            switch question {
            case .apply: outcome = await server.apply()
            case .restart: outcome = await server.start()
            case .stop: await server.stop(); return
            }
            report(outcome)
        }
    }

    private func report(_ outcome: Server.Outcome) {
        switch outcome {
        case .started: break
        case .wentBack: message = L("新设置启动不了，已换回原来的设置。", "The server didn't start with the new settings. The previous ones are back.")
        case .refused(let reason): message = L("登录验证的设置不能用，没有应用：", "These sign-in settings don't work, so nothing was applied: ") + reason
        case .failed: message = L("服务器没有启动，请看日志。", "The server didn't start. See the log.")
        }
    }

    // MARK: sections

    private var status: some View {
        Section {
            LabeledContent {
                if server.busy {
                    ProgressView().controlSize(.small)
                } else if server.status.pid == nil {
                    Button(L("启动", "Start")) { Task { report(await server.start()) } }
                } else {
                    Button(L("重启", "Restart")) { question = .restart }
                    Button(L("停止", "Stop")) { question = .stop }
                }
            } label: {
                Label {
                    Text(server.status.pid == nil ? L("已停止", "Stopped") : L("正在运行", "Running"))
                    if let address = server.status.address { Text(address).textSelection(.enabled) }
                } icon: {
                    Image(systemName: "circle.fill").foregroundStyle(server.status.pid == nil ? .red : .green)
                }
            }
            LabeledContent(L("当前连接", "Connection"), value: connection)
            Toggle(L("登录后自动启动", "Start at login"),
                   isOn: Binding(get: { server.status.startsAtLogin },
                                 set: { on in Task { await server.startAtLogin(on) } }))
        }
    }

    private var connection: String {
        let stats = server.status.stats
        guard stats.connected else { return L("没有", "None") }
        var parts = ["\(stats.width) × \(stats.height)", "\(stats.fps) fps"]
        if stats.rtt_ms > 0 { parts.append("\(stats.rtt_ms) ms") }
        if server.saved.mode == .control, server.status.pid != nil {
            parts.append(stats.mac_screens_black == true ? L("Mac 屏幕已变黑", "Mac's screens black")
                : L("Mac 屏幕没有变黑，请看日志", "Mac's screens NOT black, see the log"))
        }
        return parts.joined(separator: " · ")
    }

    private var signIn: some View {
        Section {
            let now = server.status.signIn
            Picker(L("方式", "Method"), selection: $server.draft.usesPassword) {
                Text(L("Active Directory（Kerberos），不收密码", "Active Directory (Kerberos), no passwords")).tag(false)
                Text(L("单独的密码", "A separate password")).tag(true)
            }
            .disabled(server.managed.contains("SignIn"))
            if server.draft.usesPassword {
                TextField(L("用户名", "User name"), text: $server.draft.userName, prompt: Text(NSUserName()))
                    .disabled(server.managed.contains("UserName"))
                SecureField(L("密码", "Password"), text: $server.newPassword,
                            prompt: Text(server.hasPassword ? L("已设置，输入新的来更换", "Set; type a new one to replace it")
                                : L("至少 \(Settings.shortestPassword) 个字符", "At least \(Settings.shortestPassword) characters")))
                Text(L("只用于远程连接，不要用这台 Mac 的登录密码。连接时填这里的用户名和密码。",
                       "Only for remote connections; don't use this Mac's own password. Clients sign in with this name and password."))
                    .font(.callout).foregroundStyle(.secondary)
            } else {
                if let error = now?.error {
                    Label(error, systemImage: "exclamationmark.triangle.fill").foregroundStyle(.orange)
                }
                LabeledContent(L("连接时用的名字", "Connect to")) { Text(now?.host ?? "–").textSelection(.enabled) }
                TextField(L("其他名字", "Other names"), text: $server.draft.otherNames,
                          prompt: Text(L("可选，用逗号隔开，要先加到 AD", "Optional, separated by commas; add them to AD first")))
                    .disabled(server.managed.contains("OtherNames"))
                TextField(L("允许登录的账号", "Allowed account"), text: $server.draft.allowedUser,
                          prompt: Text(server.saved.allowedUser.isEmpty ? now?.allowed ?? "" : L("这台 Mac 关联的账号", "The account linked to this Mac")))
                    .disabled(server.managed.contains("AllowedUser"))
                TextField(L("域控制器", "Domain controller"), text: $server.draft.domainController,
                          prompt: Text(L("自动查找", "Found automatically")))
                    .disabled(server.managed.contains("DomainController"))
                LabeledContent(L("密钥文件（keytab）", "Key file (keytab)")) {
                    Text(server.hasNewKeytab ? L("新文件，待应用", "New file, not applied yet") : now?.kvno.map { L("版本 \($0)", "Version \($0)") } ?? "–")
                    Button(L("更换…", "Replace…"), action: chooseKeytab)
                }
            }
            LabeledContent(L("上次登录", "Last sign-in")) {
                if let logon = server.status.logon {
                    Text(logon.accepted ? logon.account : logon.account + L("，被拒绝", ", refused"))
                    Text(logon.time, format: .dateTime.month().day().hour().minute())
                } else {
                    Text("–")
                }
            }
            LabeledContent(L("服务器证书到期", "Server certificate expires"), value: server.status.certificateEnds ?? "–")
        } header: {
            Text(L("登录验证", "Sign-in"))
        } footer: {
            if let end = server.provingUntil {
                Text(L("新的登录设置在等第一次成功登录，\(end.formatted(date: .omitted, time: .shortened)) 前没有就换回原来的。",
                       "Waiting for someone to sign in with the new settings. Without that, the previous ones come back at \(end.formatted(date: .omitted, time: .shortened))."))
                    .foregroundStyle(.orange)
            }
        }
    }

    private func chooseKeytab() {
        let panel = NSOpenPanel()
        panel.message = L("选择域控制器导出的 keytab 文件", "Choose the keytab file from the domain controller")
        guard panel.runModal() == .OK, let file = panel.url else { return }
        Task {
            if let error = await server.choose(keytab: file) {
                message = L("这个文件不能用：", "This file can't be used: ") + error
            }
        }
    }

    private var display: some View {
        Section(L("画面", "Display")) {
            Picker(L("模式", "Mode"), selection: $server.draft.mode) {
                Text(L("控制", "Control")).tag(Settings.Mode.control)
                Text(L("扩展", "Extend")).tag(Settings.Mode.extend)
                Text(L("镜像", "Mirror")).tag(Settings.Mode.mirror)
            }
            .pickerStyle(.segmented)
            .disabled(server.managed.contains("Mode"))
            Text(modeDetail).font(.callout).foregroundStyle(.secondary)
            if server.draft.mode == .control {
                flag("--lock-on-disconnect", L("断开后锁定 Mac", "Lock the Mac afterwards"),
                     L("像 Windows 一样。下次连接后，要在锁屏上输入 Mac 的密码。",
                       "As Windows does. The next session starts at the lock screen, which wants the Mac's password."))
                    .disabled(server.managed.contains("LockOnDisconnect"))
            }
            Picker(L("没有操作时断开", "Disconnect when idle"), selection: $server.draft.idleLimit) {
                Text(L("从不", "Never")).tag(0)
                // Also a number that was set by hand.
                ForEach(Set([15, 30, 60, 120, server.draft.idleLimit]).subtracting([0]).sorted(), id: \.self) { minutes in
                    Text(L("\(minutes) 分钟后", "After \(minutes) minutes")).tag(minutes)
                }
            }
            .disabled(server.managed.contains("IdleLimit"))
            if server.draft.ownDisplay {
                Picker(L("缩放", "Scaling"), selection: $server.draft.scaling) {
                    Text(L("自动", "Automatic")).tag(Settings.Scaling.fit)
                    Text("200%").tag(Settings.Scaling.on)
                    Text("100%").tag(Settings.Scaling.off)
                }
                flag("--multi-monitor", L("多显示器", "Several monitors"),
                     L("连接的电脑要勾选“使用所有监视器”。", "The client has to use all its monitors."))
                    .disabled(server.managed.contains("MultipleMonitors"))
                flag("--restore-windows-on-disconnect", L("断开后窗口移回 Mac 的屏幕", "Move windows back to the Mac's screen afterwards"))
            }
            flag("--client-display", L("帧率和指针大小跟随连接的电脑", "Frame rate and pointer size follow the client"))
            LabeledContent(L("画质", "Quality")) {
                Slider(value: $server.draft.bitrate, in: 5...60, step: 5)
                Text("\(Int(server.draft.bitrate)) Mbps").monospacedDigit().frame(width: 64, alignment: .trailing)
            }
            Toggle(isOn: $server.draft.udp) {
                Text(L("画面和声音走 UDP（试验）", "Picture and sound over UDP (experimental)"))
                Text(L("用于 Windows 的远程桌面连接。网络变差时画质会自动降低。延迟高的网络仍走 TCP。",
                       "For Remote Desktop Connection on Windows. The quality drops while the network is slow. Networks with a high delay stay on TCP."))
            }
        }
    }

    private var modeDetail: String {
        switch server.draft.mode {
        case .control:
            L("窗口移到远程会话，Mac 自己的屏幕变黑。在 Mac 上按住 Esc 2 秒会锁定它并断开连接。",
              "Windows move into the session and the Mac's own screens go black. Holding Esc for 2 seconds at the Mac locks it and ends the session.")
        case .extend:
            L("远程使用单独的屏幕，Mac 自己的屏幕保持打开，别人看得到上面的内容。",
              "The session has a display of its own. The Mac's screens stay on, and people near it see what is on them.")
        case .mirror:
            L("远程显示 Mac 自己的屏幕。", "The session shows the Mac's own screen.")
        }
    }

    private var input: some View {
        Section(L("键盘", "Keyboard")) {
            flag("--map-ctrl-to-cmd", L("Ctrl 组合键当作 ⌘ 用", "Ctrl shortcuts act as ⌘"),
                 L("例如 Ctrl+C、Ctrl+V。终端里除外。", "Such as Ctrl+C and Ctrl+V, except in terminals."))
            flag("--windows-shortcuts", L("Windows 快捷键", "Windows shortcuts"),
                 L("Win 聚焦搜索，Win+E 访达，Win+Shift+S 截图，Win+空格 换输入法，Ctrl+Alt+L 锁屏。",
                   "Win: Spotlight. Win+E: Finder. Win+Shift+S: screenshot. Win+Space: input source. Ctrl+Alt+L: lock."))
        }
    }

    private var devices: some View {
        Section {
            Toggle(L("剪贴板", "Clipboard"),
                   isOn: Binding(get: { !server.draft["--no-clipboard"] }, set: { server.draft["--no-clipboard"] = !$0 }))
                .disabled(server.managed.contains("Clipboard"))
            flag("--enable-drive-redirection", L("磁盘", "Drives")).disabled(server.managed.contains("Drives"))
            flag("--enable-printer-redirection", L("打印机", "Printers"),
                 L("连接期间，对方的打印机出现在 Mac 的打印窗口里。Mac 用户要是管理员。",
                   "While connected, the client's printers are in the Mac's print dialog. Needs an administrator of the Mac."))
                .disabled(server.managed.contains("Printers"))
            if PlugIn.included {
                flag("--remote-speaker", L("声音只在连接的电脑上播放", "Sound only plays on the client"),
                     L("像 Windows 一样。连接期间 Mac 的扬声器不出声，Mac 的音量就是远程的音量。",
                       "As with Windows. While connected the Mac's speakers are silent, and its volume is that of the session."))
                flag("--enable-camera-redirection", L("摄像头", "Camera")).disabled(server.managed.contains("Camera"))
                flag("--enable-microphone-redirection", L("麦克风", "Microphone")).disabled(server.managed.contains("Microphone"))
            }
            flag("--touch", L("触摸屏", "Touch screen"),
                 L("在 macOS 27 上最多五根手指。不支持时，手指当作鼠标用。",
                   "Up to five fingers on macOS 27. Where that isn't possible, fingers act as the mouse."))
                .disabled(server.managed.contains("Touch"))
            if Server.hasSecurityKey {
                Toggle(isOn: $server.draft.authenticator) {
                    Text(L("Windows Hello 和安全密钥", "Windows Hello and security keys"))
                    Text(L("在 Mac 的浏览器里用连接的电脑登录网站。", "Sign in to sites in the Mac's browsers with the client's."))
                }
                .disabled(server.managed.contains("SecurityKeys"))
            }
        } header: {
            Text(L("剪贴板和连接的电脑带来的设备", "Clipboard and devices of the client"))
        } footer: {
            Text(PlugIn.included
                ? L("磁盘、打印机、摄像头和麦克风还要在连接的电脑上勾选。", "Drives, printers, camera and microphone also have to be ticked on the client.")
                : L("磁盘和打印机还要在连接的电脑上勾选。这个版本不带扬声器、摄像头、麦克风和安全密钥，它们需要 Apple 批准。",
                    "Drives and printers also have to be ticked on the client. This build has no speaker, camera, microphone or security key, which need Apple's approval."))
        }
    }

    private var plugIns: some View {
        Section {
            plugIn(.camera, L("摄像头", "Camera"))
            plugIn(.microphone, L("扬声器和麦克风", "Speaker and microphone"))
        } header: {
            Text(L("插件", "Plug-ins"))
        } footer: {
            Text(L("用到时会自动安装。要移除，先在上面关掉用到它的开关并应用。",
                   "Installed when needed. To remove one, first turn off the switches above that use it and apply."))
        }
    }

    private func plugIn(_ plugIn: PlugIn, _ name: String) -> some View {
        LabeledContent(name) {
            let state = server.status.plugIns[plugIn] ?? .off
            switch state {
            case .on: Text(L("已安装", "Installed")).foregroundStyle(.green)
            case .waiting: Text(L("等你允许", "Waiting for you")).foregroundStyle(.orange)
            case .off: Text(L("未安装", "Not installed")).foregroundStyle(.secondary)
            }
            if state == .waiting {
                Button(L("打开设置", "Open")) { open(.extensions) }
            } else if server.changing.contains(plugIn) {
                ProgressView().controlSize(.small)
            } else if state == .off {
                Button(L("安装", "Install")) { change(plugIn, install: true) }
            } else {
                Button(L("移除", "Remove")) { change(plugIn, install: false) }
                    .disabled(plugIn.flags.contains { server.saved[$0] })
            }
        }
    }

    private func change(_ plugIn: PlugIn, install: Bool) {
        Task {
            switch await server.change(plugIn, install: install) {
            case .done: break
            case .afterRestart: message = L("重启这台 Mac 后生效。", "Takes effect after this Mac restarts.")
            case .failed(let reason): message = L("macOS 没有完成：", "macOS didn't do it: ") + reason
            }
        }
    }

    private var permissions: some View {
        Section(L("权限", "Permissions")) {
            let granted = server.status.permissions
            row(L("屏幕录制", "Screen Recording"), granted.map { $0.screen ? .on : .off }, .screen)
            row(L("\(controlPane)（键盘和鼠标）", "\(controlPane) (keyboard and mouse)"), granted.map { $0.accessibility ? .on : .off },
                .accessibility)
            row(L("本地网络", "Local Network"), nil, .network)
        }
    }

    /// `nil`: only macOS can tell.
    private func row(_ name: String, _ state: ExtensionState?, _ pane: Pane) -> some View {
        LabeledContent(name) {
            switch state {
            case .on: Text(L("已允许", "Allowed")).foregroundStyle(.green)
            case .waiting: Text(L("等你允许", "Waiting for you")).foregroundStyle(.orange)
            case .off: Text(L("未启用", "Off")).foregroundStyle(.secondary)
            case nil: Text(L("在系统设置里查看", "See System Settings")).foregroundStyle(.secondary)
            }
            if state != .on { Button(L("打开设置", "Open")) { open(pane) } }
        }
    }

    private func flag(_ flag: String, _ name: String, _ detail: String? = nil) -> some View {
        Toggle(isOn: $server.draft[flag]) {
            Text(name)
            if let detail { Text(detail) }
        }
    }

    private func checkForUpdates() {
        checking = true
        Task {
            defer { checking = false }
            switch await Release.check(installed: Server.version) {
            case .upToDate: message = L("已是最新版本：\(Server.version)", "This is the newest version: \(Server.version)")
            case .none: message = L("还没有发布过版本。", "Nothing has been released yet.")
            case .failed: message = L("没能查到更新，请稍后再试。", "Couldn't look for updates. Try again later.")
            case .newer(let version, let page): update = (version, page)
            }
        }
    }

    private var footer: some View {
        HStack {
            Button(L("打开日志", "Open Log")) { NSWorkspace.shared.open(Paths.log) }
            Button(L("检查更新", "Check for Updates"), action: checkForUpdates).disabled(checking)
            Spacer()
            if server.changed {
                Button(L("还原", "Revert")) { server.revert() }
            }
            Button(L("应用并重启", "Apply and Restart")) { question = .apply }
                .keyboardShortcut(.defaultAction)
                .disabled(!server.changed || server.busy)
        }
    }
}
