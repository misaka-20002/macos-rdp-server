// "macOS RDP Admin Console": looks after the main service of this Mac. It installs it, says what is wrong, and lets people
// in. It does nothing by itself: service.sh does the work, and the manager knows what is wrong. What each person chooses
// for themselves is in Person.swift.
import SwiftUI

@main
@MainActor
enum Main {
    static let name = "macOS RDP Admin Console"
    static let size = NSSize(width: 820, height: 600)

    static func main() {
        let arguments = CommandLine.arguments
        if arguments.count > 2, arguments[1] == "--render" { exit(render(to: arguments[2])) }
        let service = Service()
        OneWindow(name, size, ConsoleView(service: service)) { await service.check() }.run()
    }

    /// Draws each page with sample values into this folder.
    static func render(to folder: String) -> Int32 {
        let findings = [
            Finding(.good, L("正在端口 3389 上等待客户端", "Waiting for clients on port 3389"),
                    more: L("客户端可以用这些名字：mac.example.com", "Clients can use these names: mac.example.com")),
            Finding(.good, L("EXAMPLE.COM 的域控制器有回应", "The domain controller of EXAMPLE.COM answers")),
            Finding(.bad, L("macOS 不让服务器录制屏幕", "macOS doesn't let the server record the screen"),
                    more: L("在“系统设置 → 隐私与安全性 → 屏幕与系统音频录制”里打开 macOS RDP。",
                            "Turn on macOS RDP in System Settings → Privacy & Security → Screen & System Audio Recording.")),
            Finding(.note, L("这台 Mac 空闲 10 分钟后会睡眠", "This Mac goes to sleep after 10 idle minutes"), fix: ["awake"]),
            Finding(.good, L("ann（ann@EXAMPLE.COM）可以连接", "ann (ann@EXAMPLE.COM) can connect"), person: "ann"),
            Finding(.note, L("bob（bob@EXAMPLE.COM）可以连接，但每次要输入 Mac 密码", "bob (bob@EXAMPLE.COM) can connect, but has to type the Mac's password each time"),
                    more: L("给账户做一张登录卡，就不用输了。", "A login card for the account does it for them."), fix: ["pair", "bob"], person: "bob"),
        ]
        let new = Service(sample: [], state: .missing)
        let newLocal = Service(sample: [], state: .missing, local: true)
        let local = Service(sample: findings, state: .current, local: true)
        let works = Service(sample: findings, state: .current)
        for (page, service, file) in ConsoleView.Page.allCases.map({ ($0, works, $0.rawValue) }) + [(.status, new, "new-status"), (.logon, new, "new-logon"),
                                                                                                              (.logon, newLocal, "new-local"), (.logon, local, "local"), (.people, local, "local-people")] {
            guard OneWindow(name, size, ConsoleView(service: service, page: page)).render(to: "\(folder)/\(file).png") else { return 1 }
        }
        let asks = AdministratorSheet(asks: Asks(L("要修改这台 Mac 的远程桌面服务。", "This changes the remote desktop service of this Mac."))) {}
        return OneWindow(name, NSSize(width: 420, height: 220), asks).render(to: "\(folder)/administrator.png") ? 0 : 1
    }
}
