// Logons without a domain: the part of the window for the remote passwords. ../service.sh gives them to the service
// (connection/src/local.rs), which keeps no more than a hash.
import OpenDirectory
import SwiftUI

/// As in connection/src/local.rs.
private let shortest = 12

struct PasswordSection: View {
    @ObservedObject var service: Service
    @Binding var account: String
    @State private var password = ""
    @State private var again = ""

    var body: some View {
        Section {
            Picker(L("Mac 账户", "Mac account"), selection: $account) {
                Text(L("请选择", "Choose")).tag("")
                ForEach(service.accounts, id: \.self) { name in
                    Text(service.withPassword.contains(name) ? L("\(name)（已有远程密码）", "\(name) (has a remote password)") : name).tag(name)
                }
            }
            SecureField(L("远程密码", "Remote password"), text: $password)
            SecureField(L("再输一次", "Again"), text: $again)
            HStack {
                Spacer()
                Button(L("设置密码…", "Set Password…")) {
                    Task {
                        if await service.setPassword(account, password, again) { (account, password, again) = ("", "", "") }
                    }
                }
                .disabled(account.isEmpty || password.isEmpty || again.isEmpty)
            }
        } header: {
            Text(L("远程密码", "Remote passwords"))
        } footer: {
            Text(L("只用来远程登录，至少 \(shortest) 个字符，不能和 Mac 密码相同。登录时，用户名填 Mac 账户名。设好马上生效，不会断开别人。",
                   "Only for remote logons, with \(shortest) characters or more, and not the Mac's password. People log on with the name of their Mac account. It takes effect at once, and disconnects nobody."))
        }
    }
}

extension Service {
    func setPassword(_ account: String, _ password: String, _ again: String) async -> Bool {
        if password != again {
            trouble = L("两次输入的不一样。", "The two passwords aren't the same.")
            return false
        }
        if password.count < shortest {
            trouble = L("至少要 \(shortest) 个字符。", "It needs \(shortest) characters or more.")
            return false
        }
        do {
            guard try !isMacPassword(password, of: account) else {
                trouble = L("这是 \(account) 的 Mac 密码。请另外选一个：服务要保存远程密码的哈希，万一泄露，不该连累 Mac 账户。",
                            "This is the Mac password of \(account). Choose another one: the service keeps a hash of the remote password, and if that gets out, the Mac account should still be safe.")
                return false
            }
        } catch {
            trouble = L("没能检查这是不是 \(account) 的 Mac 密码，所以没有设置。稍后再试。",
                        "It couldn't be checked whether this is the Mac password of \(account), so it wasn't set. Try again later.")
                + "\n\n" + error.localizedDescription
            return false
        }
        return await add(account, password: password)
    }

    private func isMacPassword(_ password: String, of account: String) throws -> Bool {
        let node = try ODNode(session: ODSession.default(), type: ODNodeType(kODNodeTypeLocalNodes))
        let record = try node.record(withRecordType: kODRecordTypeUsers, name: account, attributes: nil)
        do {
            try record.verifyPassword(password)
            return true
        } catch let error as NSError where error.code == Int(kODErrorCredentialsInvalid.rawValue) {
            return false
        }
    }
}
