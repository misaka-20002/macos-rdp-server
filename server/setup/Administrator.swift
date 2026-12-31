// What only an administrator may do. The window asks for the password itself: macOS's own password window takes the
// keyboard away from everything else, and over a remote connection it can stay behind without a pointer.
import SwiftUI

/// Waits for the password of the person at this console.
@MainActor
final class Asks: Identifiable {
    let why: String
    private var answer: CheckedContinuation<String?, Never>?

    init(_ why: String, _ answer: CheckedContinuation<String?, Never>? = nil) { (self.why, self.answer) = (why, answer) }

    /// Nil is Cancel. Only the first answer counts.
    func say(_ password: String?) {
        answer?.resume(returning: password)
        answer = nil
    }
}

struct AdministratorSheet: View {
    let asks: Asks
    let done: () -> Void
    @State private var password = ""
    @State private var wrong: String?
    @State private var checks = false
    @FocusState private var types: Bool

    var body: some View {
        VStack(alignment: .leading, spacing: 14) {
            HStack(alignment: .top, spacing: 12) {
                Image(systemName: "lock.fill").font(.largeTitle).foregroundStyle(.secondary)
                VStack(alignment: .leading, spacing: 4) {
                    Text(L("需要管理员权限", "This needs an administrator")).font(.headline)
                    Text(asks.why)
                    Text(L("输入 \(NSUserName()) 的 Mac 密码。只用这一次，不会保存。", "Type the Mac password of \(NSUserName()). It is used this once, and not kept."))
                        .foregroundStyle(.secondary)
                }
                .fixedSize(horizontal: false, vertical: true)
            }
            SecureField(L("Mac 密码", "Mac password"), text: $password)
                .textFieldStyle(.roundedBorder)
                .focused($types)
                .disabled(checks)
            if let wrong { Text(wrong).foregroundStyle(.red).fixedSize(horizontal: false, vertical: true) }
            HStack {
                if checks { ProgressView().controlSize(.small) }
                Spacer()
                Button(L("取消", "Cancel"), role: .cancel) { finish(nil) }.keyboardShortcut(.cancelAction)
                Button(L("继续", "Continue")) { Task { await check() } }
                    .keyboardShortcut(.defaultAction)
                    .disabled(password.isEmpty || checks)
            }
        }
        .padding(20)
        .frame(width: 420)
        .onAppear { types = true }
    }

    private func finish(_ password: String?) {
        asks.say(password)
        done()
    }

    private func check() async {
        (checks, wrong) = (true, nil)
        let typed = password
        do {
            if try await Task.detached(operation: { try isMacPassword(typed, of: NSUserName()) }).value { return finish(typed) }
            wrong = L("密码不对。", "The password is wrong.")
        } catch {
            wrong = error.localizedDescription
        }
        (checks, password) = (false, "")
        // The field can take the keyboard again only once it isn't disabled any more.
        DispatchQueue.main.async { types = true }
    }
}

extension Service {
    /// Runs this as root. Nil if the person changed their mind.
    func asAdministrator(_ command: [String], output: URL?) async -> Done? {
        let why = L("要修改这台 Mac 的远程桌面服务。", "This changes the remote desktop service of this Mac.")
        // sudo is for administrators only.
        guard await run("/usr/bin/id", ["-G"]).output.split(whereSeparator: \.isWhitespace).contains("80") else {
            return await asSomebodyElse(command, output, why)
        }
        let password = await withCheckedContinuation { asks = Asks(why, $0) }
        guard let password else { return nil }
        var command = ["/usr/bin/env", "PATH=/usr/bin:/bin:/usr/sbin:/sbin"] + command
        if let output { command = ["/bin/sh", "-c", "exec \"$@\" >> \"$0\"", output.path] + command }
        return await run("/usr/bin/sudo", ["-k", "-S", "-p", "", "--"] + command, input: password + "\n")
    }

    /// For people who aren't administrators, macOS asks for the name and password of one.
    private func asSomebodyElse(_ command: [String], _ output: URL?, _ why: String) async -> Done? {
        var command = command.map(quoted).joined(separator: " ")
        if let output { command += " >> " + quoted(output.path) }
        let script = """
            on run argv
            do shell script (item 1 of argv) with prompt (item 2 of argv) with administrator privileges
            end run
            """
        let done = await run("/usr/bin/osascript", ["-e", script, command, why])
        // Cancel.
        return !done.worked && done.errors.contains("(-128)") ? nil : done
    }
}

/// For a shell.
private func quoted(_ text: String) -> String { "'" + text.replacingOccurrences(of: "'", with: "'\\''") + "'" }
