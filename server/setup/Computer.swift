// The Mac's computer account in Active Directory: the part of the window for it, and the commands for an
// administrator who would rather run them on a domain controller. ../domain.sh makes the account, and the service does
// the rest (connection/src/computer.rs).
import SwiftUI

struct Computer: Equatable {
    /// What clients connect to.
    var name = ""
    var realm = ""
    /// Without the $.
    var account = ""

    /// Only what is safe in a command. Nil if it is all right.
    var wrong: String? {
        if name.wholeMatch(of: #/[A-Za-z0-9-]+(\.[A-Za-z0-9-]+)+/#) == nil {
            return L("名字要写完整，例如 mac.example.com。", "Write the whole name, such as mac.example.com.")
        }
        if realm.wholeMatch(of: #/[A-Za-z0-9-]+(\.[A-Za-z0-9-]+)*/#) == nil {
            return L("域要写成 EXAMPLE.COM 这样。", "Write the domain as EXAMPLE.COM.")
        }
        if account.wholeMatch(of: #/[A-Za-z0-9-]{1,15}/#) == nil {
            return L("账户名最多 15 个字符，只能用字母、数字和“-”。", "The account's name has up to 15 letters, digits and “-”.")
        }
        return nil
    }

    /// What to suggest for a Mac that clients call `name`.
    init(for name: String) {
        let parts = name.split(separator: ".", maxSplits: 1).map(String.init)
        guard parts.count == 2 else { self.init(); return }
        self.init(name: name, realm: parts[1].uppercased(), account: String(parts[0].uppercased().prefix(11)) + "-RDP")
    }

    init(name: String = "", realm: String = "", account: String = "") {
        (self.name, self.realm, self.account) = (name, realm, account)
    }

    /// The service names of this name and the `others`, also without the domain.
    func services(_ others: String) -> [String] {
        var all: [String] = []
        for name in [name] + others.split(separator: ",").map({ String($0).trimmed }) {
            for name in [name, String(name.prefix { $0 != "." })] where name.wholeMatch(of: #/[A-Za-z0-9.-]+/#) != nil {
                let service = "TERMSRV/\(name.lowercased())"
                if !all.contains(service) { all.append(service) }
            }
        }
        return all
    }

    /// For PowerShell.
    private func list(_ others: String) -> String { services(others).map { "'\($0)'" }.joined(separator: ",") }

    private func secret(_ password: String) -> String { "(ConvertTo-SecureString '\(password)' -AsPlainText -Force)" }

    /// Makes the account. It gets the names of `others` as well, unless they still belong to another account.
    func creation(_ password: String, others: String, names: Bool) -> String {
        let services = names ? " -ServicePrincipalNames \(list(others))" : ""
        return "New-ADComputer -Name '\(account)' -SAMAccountName '\(account)$' -DNSHostName '\(name)'\(services)"
            + " -KerberosEncryptionType AES256 -Enabled $true -AccountPassword \(secret(password))"
    }

    func reset(_ password: String) -> String {
        "Set-ADAccountPassword -Identity '\(account)$' -Reset -NewPassword \(secret(password)); Enable-ADAccount -Identity '\(account)$'"
    }

    /// What domain.sh does with "give": to the account of the keytab, which ktpass has given this name for logging on.
    func givesNamesBack(_ others: String, keytab: String) -> String {
        "$to = Get-ADObject -LDAPFilter '(userPrincipalName=TERMSRV/\(keytab)@\(realm.uppercased()))'; if (-not $to) { throw 'no such account' }; foreach ($spn in \(list(others))) { "
            + "$has = Get-ADObject -LDAPFilter \"(servicePrincipalName=$spn)\"; "
            + "if ($has.ObjectGUID -ne $to.ObjectGUID) { "
            + "$has | ForEach-Object { \"$spn <- $($_.Name)\"; Set-ADObject $_ -Remove @{servicePrincipalName=$spn} }; "
            + "Set-ADObject $to -Add @{servicePrincipalName=$spn} } }"
    }
}

struct ComputerSection: View {
    @ObservedObject var service: Service
    @State private var joinsAgain = false
    @State private var wasDeleted = false
    @State private var chosen = Computer()
    /// With their password they join this Mac, and nothing keeps it.
    @State private var admin = ""
    @State private var password = ""

    var body: some View {
        Section {
            if let joined = service.joined, !joinsAgain, service.oneTime == nil {
                HStack {
                    Text(L("已加入 \(joined.realm)，账户是 \(joined.account)", "Joined \(joined.realm) as \(joined.account)"))
                    Spacer()
                    Button(L("重新加入…", "Join Again…")) { joinsAgain = true }
                }
                if service.hasKeytab, !service.keytabName.isEmpty { names(joined) }
            } else if let password = service.oneTime, !service.joinsItself {
                command(password)
            } else {
                fields
            }
        } header: {
            Text(L("计算机账户", "Computer account"))
        } footer: {
            Text(L("代替 keytab：Mac 在域里有自己的账户，密码由它自己保管和更换。macOS 本身不加入域。",
                   "In place of a keytab: the Mac has an account of its own in the domain, and looks after the password itself. macOS itself doesn't join."))
        }
        .onAppear { suggest() }
        .onChange(of: service.names) { suggest() }
    }

    private func suggest() {
        guard chosen == Computer() || service.state == .missing else { return }
        chosen = service.joined ?? (service.choice == Computer()
            ? Computer(for: String(service.names.split(separator: ",").first ?? "").trimmed) : service.choice)
    }

    @ViewBuilder private var fields: some View {
        TextField(L("Mac 的名字", "The Mac's name"), text: $chosen.name, prompt: Text(verbatim: "mac.example.com"))
        TextField(L("域", "Domain"), text: $chosen.realm, prompt: Text(verbatim: "EXAMPLE.COM"))
        TextField(L("账户名", "Account"), text: $chosen.account, prompt: Text(verbatim: "MAC-RDP"))
        logon
        HStack {
            Spacer()
            if joinsAgain { Button(L("取消", "Cancel")) { joinsAgain = false } }
            Button(service.state == .missing ? L("加入并安装…", "Join and Install…") : L("加入…", "Join…")) {
                Task {
                    let (admin, password) = logsOn()
                    if await service.join(tidy, admin: admin, password: password) { (joinsAgain, wasDeleted) = (false, false) }
                }
            }
            .buttonStyle(.borderedProminent)
            .disabled(admin.trimmed.isEmpty || password.isEmpty)
        }
        DisclosureGroup(L("不想在这台 Mac 上输入这个密码", "Without typing that password on this Mac")) {
            if service.joined != nil {
                Toggle(L("账户已经从域里删除了", "The account was deleted from the domain"), isOn: $wasDeleted)
            }
            HStack {
                Text(L("生成一条命令，在域控制器上运行。", "Makes a command to run on a domain controller."))
                    .font(.callout).foregroundStyle(.secondary)
                Spacer()
                Button(L("生成命令", "Make the Command")) {
                    chosen = tidy
                    service.prepare(chosen)
                }
            }
        }
    }

    private var tidy: Computer {
        Computer(name: chosen.name.trimmed.lowercased(), realm: chosen.realm.trimmed.uppercased(), account: chosen.account.trimmed.uppercased())
    }

    /// Someone who may add computers to the domain, as when any computer joins.
    @ViewBuilder private var logon: some View {
        TextField(L("域管理员", "Domain administrator"), text: $admin, prompt: Text(verbatim: "administrator@EXAMPLE.COM"))
        SecureField(L("密码", "Password"), text: $password)
    }

    /// The password is typed for one thing only.
    private func logsOn() -> (String, String) {
        defer { password = "" }
        return (admin.trimmed, password)
    }

    @ViewBuilder private func command(_ password: String) -> some View {
        let computer = service.choice
        Text(L("1. 在域控制器上，用管理员身份的 PowerShell 运行：", "1. Run this in PowerShell on a domain controller, as an administrator:"))
        Command(text: service.joined != nil && !wasDeleted ? computer.reset(password)
            : computer.creation(password, others: service.names, names: !service.hasKeytab))
        Text(service.state == .missing
            ? L("2. 然后马上点下面的“安装…”。命令里的密码只用一次，服务会立刻换掉它。", "2. Then choose Install below right away. The password in the command is used once: the service replaces it.")
            : L("2. 然后马上点“继续”。命令里的密码只用一次，服务会立刻换掉它。没有人会断开。", "2. Then choose Continue right away. The password in the command is used once: the service replaces it. Nobody is disconnected."))
        HStack {
            Spacer()
            Button(L("取消", "Cancel")) { service.prepare(nil) }
            if service.state != .missing {
                Button(L("继续…", "Continue…")) {
                    Task {
                        await service.join()
                        if service.oneTime == nil { (joinsAgain, wasDeleted) = (false, false) }
                    }
                }.buttonStyle(.borderedProminent)
            }
        }
    }

    @ViewBuilder private func names(_ joined: Computer) -> some View {
        DisclosureGroup(L("从 keytab 换过来，或退回", "Change over from the keytab, or back")) {
            Text(L("名字归谁，客户端就用谁的密钥登录。移交后，服务在半分钟内自动跟上，已连接的人不会断开；这期间新的连接可能失败，再连一次就行。",
                   "Clients log on with the key of whoever has the Mac's name. The service follows within half a minute and disconnects nobody; new connections may fail until then."))
                .font(.callout).foregroundStyle(.secondary)
            logon
            HStack {
                Spacer()
                move(L("退回 keytab", "Back to the Keytab"), joined, takes: false)
                move(L("把名字移交给 \(joined.account)", "Give the Name to \(joined.account)"), joined, takes: true).buttonStyle(.borderedProminent)
            }
            Text(L("**先把下面这条存到别处。** 换过来后连不上时，在域控制器上运行它，就又能用 keytab 登录，不需要碰 Mac。",
                   "**Keep a copy of this elsewhere first.** If nobody can connect afterwards, run it on a domain controller: the keytab works again, without anyone at the Mac."))
                .font(.callout).foregroundStyle(.secondary)
            Command(text: joined.givesNamesBack(service.allNames, keytab: service.keytabName))
        }
    }

    private func move(_ title: String, _ joined: Computer, takes: Bool) -> some View {
        Button(title) {
            Task {
                let (admin, password) = logsOn()
                await service.giveNames(to: joined, takes: takes, admin: admin, password: password)
            }
        }
        .disabled(admin.trimmed.isEmpty || password.isEmpty)
    }
}

/// Something to run elsewhere.
private struct Command: View {
    let text: String
    @State private var copied = false

    var body: some View {
        HStack(alignment: .top) {
            Text(text).font(.system(.caption, design: .monospaced)).textSelection(.enabled)
            Spacer()
            Button(copied ? L("已拷贝", "Copied") : L("拷贝", "Copy")) {
                NSPasteboard.general.clearContents()
                copied = NSPasteboard.general.setString(text, forType: .string)
            }
        }
    }
}

/// 48 characters that need no quoting.
func randomPassword() -> String {
    let characters = Array("ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_")
    var generator = SystemRandomNumberGenerator()
    return String((0..<48).map { _ in characters.randomElement(using: &generator)! })
}
