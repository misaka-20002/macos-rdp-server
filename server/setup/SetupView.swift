import SwiftUI
import UniformTypeIdentifiers

struct SetupView: View {
    @ObservedObject var service: Service
    @State private var account = ""
    @State private var user = ""
    @State private var choosesKeytab = false
    @State private var asksToRemove = false
    @State private var asksToTake = false

    var body: some View {
        Form {
            if service.state != .missing { checks }
            if service.state != .older { ComputerSection(service: service) }
            settings
            if service.state == .current, service.door != .none { door }
            if service.state != .missing { people }
        }
        .formStyle(.grouped)
        .disabled(service.busy != nil)
        .safeAreaInset(edge: .bottom) { progress }
        .fileImporter(isPresented: $choosesKeytab, allowedContentTypes: [.item]) { chosen in
            if case .success(let file) = chosen { service.keytab = file }
        }
        .alert(L("没有成功", "It didn't work"), isPresented: Binding(get: { service.trouble != nil }, set: { _ in service.trouble = nil })) {
        } message: {
            Text(service.trouble ?? "")
        }
        .confirmationDialog(L("从这台 Mac 移除远程桌面服务？", "Remove the remote desktop service from this Mac?"), isPresented: $asksToRemove) {
            Button(L("移除", "Remove"), role: .destructive) { Task { await service.remove() } }
        } message: {
            Text(L("所有人都会断开。用户名单、证书和这里的 keytab 也会删除，日志会留下。",
                   "Everyone is disconnected. The list of users, the certificate and its copy of the keytab go too; the logs stay."))
        }
    }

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
            LabeledContent("Keytab") {
                Text(service.keytab?.lastPathComponent ?? (service.hasKeytab ? L("保持现在的", "As it is") : L("没有", "None")))
                    .foregroundStyle(.secondary)
                Button(L("选择…", "Choose…")) { choosesKeytab = true }
            }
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
            Text(L("安装或更新会断开正在用的人，他们的程序不会关闭。",
                   "Installing or updating disconnects whoever is connected. Their programs keep running."))
        }
    }

    private var door: some View {
        Section {
            HStack {
                Text(service.door == .open ? L("3389 现在由旧服务使用", "The old server has port 3389")
                    : L("3389 现在由这个服务使用，旧服务已收起", "This service has port 3389, and the old server is put away"))
                Spacer()
                Button(service.door == .open ? L("接管…", "Take Over…") : L("退回旧服务…", "Go Back…")) { asksToTake = true }
            }
        } header: {
            Text(L("平常的端口 3389", "The usual port, 3389"))
        }
        .confirmationDialog(service.door == .open ? L("让这个服务接管 3389？", "Give port 3389 to this service?")
            : L("把 3389 交还给旧服务？", "Give port 3389 back to the old server?"), isPresented: $asksToTake) {
            Button(service.door == .open ? L("接管", "Take Over") : L("退回", "Go Back")) {
                let takes = service.door == .open
                Task { await service.take(takes) }
            }
        } message: {
            Text(service.door == .open
                ? L("所有人都会断开。之后请用 3389 重新连接：10 分钟内没有人打开桌面，就会自动退回旧服务。",
                    "Everyone is disconnected. Connect again on port 3389: if nobody gets to a desktop in 10 minutes, the old server comes back by itself.")
                : L("所有人都会断开。这个服务会回到 3393。", "Everyone is disconnected. This service goes back to port 3393."))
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
