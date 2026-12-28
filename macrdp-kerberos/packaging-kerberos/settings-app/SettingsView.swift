import SwiftUI

/// Chinese or English, as the Mac is set.
func L(_ chinese: String, _ english: String) -> String {
    Locale.preferredLanguages.first?.hasPrefix("zh") == true ? chinese : english
}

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

    enum Question { case apply, restart, stop }

    var body: some View {
        VStack(spacing: 0) {
            Form {
                status
                signIn
                display
                input
                devices
                plugIns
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
        return parts.joined(separator: " · ")
    }

    private var signIn: some View {
        Section {
            let now = server.status.signIn
            LabeledContent(L("方式", "Method"), value: L("Active Directory（Kerberos），不收密码", "Active Directory (Kerberos), no passwords"))
            if let error = now?.error {
                Label(error, systemImage: "exclamationmark.triangle.fill").foregroundStyle(.orange)
            }
            LabeledContent(L("连接时用的名字", "Connect to")) { Text(now?.host ?? "–").textSelection(.enabled) }
            TextField(L("其他名字", "Other names"), text: $server.draft.otherNames,
                      prompt: Text(L("可选，用逗号隔开，要先加到 AD", "Optional, separated by commas; add them to AD first")))
            TextField(L("允许登录的账号", "Allowed account"), text: $server.draft.allowedUser,
                      prompt: Text(server.saved.allowedUser.isEmpty ? now?.allowed ?? "" : L("这台 Mac 关联的账号", "The account linked to this Mac")))
            TextField(L("域控制器", "Domain controller"), text: $server.draft.domainController,
                      prompt: Text(L("自动查找", "Found automatically")))
            LabeledContent(L("密钥文件（keytab）", "Key file (keytab)")) {
                Text(server.hasNewKeytab ? L("新文件，待应用", "New file, not applied yet") : now?.kvno.map { L("版本 \($0)", "Version \($0)") } ?? "–")
                Button(L("更换…", "Replace…"), action: chooseKeytab)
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
            Toggle(isOn: $server.draft.ownDisplay) {
                Text(L("远程使用单独的屏幕", "A display of its own"))
                Text(L("大小跟随连接的电脑。关掉则显示 Mac 自己的屏幕。", "At the client's size. Off shows the Mac's own screen."))
            }
            if server.draft.ownDisplay {
                Picker(L("缩放", "Scaling"), selection: $server.draft.scaling) {
                    Text(L("自动", "Automatic")).tag(Settings.Scaling.fit)
                    Text("200%").tag(Settings.Scaling.on)
                    Text("100%").tag(Settings.Scaling.off)
                }
                flag("--multi-monitor", L("多显示器", "Several monitors"),
                     L("连接的电脑要勾选“使用所有监视器”。", "The client has to use all its monitors."))
                flag("--restore-windows-on-disconnect", L("断开后窗口移回 Mac 的屏幕", "Move windows back to the Mac's screen afterwards"))
            }
            flag("--client-display", L("帧率和指针大小跟随连接的电脑", "Frame rate and pointer size follow the client"))
            LabeledContent(L("画质", "Quality")) {
                Slider(value: $server.draft.bitrate, in: 5...60, step: 5)
                Text("\(Int(server.draft.bitrate)) Mbps").monospacedDigit().frame(width: 64, alignment: .trailing)
            }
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
            flag("--enable-drive-redirection", L("磁盘", "Drives"))
            flag("--enable-camera-redirection", L("摄像头", "Camera"))
            flag("--enable-microphone-redirection", L("麦克风", "Microphone"))
            Toggle(isOn: $server.draft.authenticator) {
                Text(L("Windows Hello 和安全密钥", "Windows Hello and security keys"))
                Text(L("在 Mac 的浏览器里用连接的电脑登录网站。", "Sign in to sites in the Mac's browsers with the client's."))
            }
        } header: {
            Text(L("连接的电脑带来的设备", "Devices of the client"))
        } footer: {
            Text(L("磁盘、摄像头和麦克风还要在连接的电脑上勾选。", "Drives, camera and microphone also have to be ticked on the client."))
        }
    }

    private var plugIns: some View {
        Section {
            plugIn(.securityKey, L("安全密钥", "Security key"))
            plugIn(.camera, L("摄像头", "Camera"))
            plugIn(.microphone, L("麦克风", "Microphone"))
        } header: {
            Text(L("插件", "Plug-ins"))
        } footer: {
            Text(L("用到时会自动安装。要移除，先在上面关掉对应的开关并应用。",
                   "Installed when needed. To remove one, first turn its switch above off and apply."))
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
                    .disabled(server.saved[plugIn.flag])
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
            row(L("辅助功能（键盘和鼠标）", "Accessibility (keyboard and mouse)"), granted.map { $0.accessibility ? .on : .off },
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

    private var footer: some View {
        HStack {
            Button(L("打开日志", "Open Log")) { NSWorkspace.shared.open(Paths.log) }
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
