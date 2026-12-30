// "macOS RDP": what each person chooses for themselves, and what macOS allows. It needs no administrator, and disconnects
// nobody. It has the App ID of the session's agent, so macOS shows the capture and the permissions under its name, and
// both have the same preferences (agent/src/choices.rs). macOS also takes the drivers from it: Drivers.swift.
import ApplicationServices
import SwiftUI

@main
@MainActor
enum Main {
    static let name = "macOS RDP"
    static let size = NSSize(width: 480, height: 620)

    static func main() {
        let arguments = CommandLine.arguments
        if arguments.count > 3, arguments[1] == "--driver" { DriverRequest.run(arguments[2], arguments[3]) }
        if arguments.count > 2, arguments[1] == "--render" {
            exit(OneWindow(name, size, PersonView(person: Person(sample: ["map-ctrl-to-cmd", "windows-shortcuts"]))).render(to: arguments[2]) ? 0 : 1)
        }
        let person = Person()
        OneWindow(name, size, PersonView(person: person)) { await person.look() }.run()
    }
}

@MainActor
final class Person: ObservableObject {
    private static let key = "Keyboard"

    /// Options of the agent, without their "--".
    @Published private(set) var keys: Set<String>
    /// Not what everybody has.
    @Published private(set) var own: Bool
    @Published private(set) var screen = true
    @Published private(set) var input = true
    /// Nil if this version was built without them.
    @Published private(set) var passkeys: Bool?
    private let isSample: Bool

    init() {
        let chosen = UserDefaults.standard.stringArray(forKey: Self.key)
        (keys, own, isSample) = (chosen.map(Set.init) ?? Installed.keys, chosen != nil, false)
    }

    init(sample: Set<String>) { (keys, own, passkeys, isSample) = (sample, true, false, true) }

    func set(_ key: String, _ on: Bool) {
        if on { keys.insert(key) } else { keys.remove(key) }
        own = true
        UserDefaults.standard.set(keys.sorted(), forKey: Self.key)
    }

    func likeEverybody() {
        UserDefaults.standard.removeObject(forKey: Self.key)
        (keys, own) = (Installed.keys, false)
    }

    func look() async {
        guard !isSample else { return }
        // Neither asks the person.
        (screen, input) = (CGPreflightScreenCaptureAccess(), AXIsProcessTrusted())
        guard let id = Bundle.main.bundleIdentifier, FileManager.default.fileExists(atPath: Installed.app + Installed.passkeys) else { return passkeys = nil }
        passkeys = Passkeys.areOn(await run("/usr/bin/pluginkit", ["-m", "-i", id + ".passkeys"]).output)
    }
}

struct PersonView: View {
    @ObservedObject var person: Person

    var body: some View {
        Form {
            Section {
                key("map-ctrl-to-cmd", L("Ctrl 组合键当作 ⌘ 用", "Ctrl shortcuts act as ⌘"),
                    L("例如 Ctrl+C、Ctrl+V。终端里除外。", "Such as Ctrl+C and Ctrl+V, except in terminals."))
                key("windows-shortcuts", L("Windows 快捷键", "Windows shortcuts"),
                    L("Win 聚焦搜索，Win+E 访达，Win+Shift+S 截图，Win+空格 换输入法，Ctrl+Alt+L 锁屏。",
                      "Win: Spotlight. Win+E: Finder. Win+Shift+S: screenshot. Win+Space: input source. Ctrl+Alt+L: lock."))
                DisclosureGroup(L("更多", "More")) { more }
            } header: {
                Text(L("快捷键", "Shortcuts"))
            }
            Section {
                key("reverse-scroll", L("反转滚轮方向", "Reverse the wheel"), L("滚轮的方向和 Windows 相反时打开。", "If the wheel turns the wrong way for you."))
            } header: {
                Text(L("鼠标", "Mouse"))
            } footer: {
                HStack {
                    Text(L("只对您的账户生效，马上生效，不会断开。", "Only for your account, at once, and without disconnecting."))
                    Spacer()
                    if person.own { Button(L("恢复默认", "Use Defaults")) { person.likeEverybody() }.controlSize(.small) }
                }
            }
            Section {
                permission(person.screen, L("屏幕录制", "Screen recording"), "Privacy_ScreenCapture")
                permission(person.input, L("控制键盘和鼠标", "Using the keyboard and the mouse"), "Privacy_Accessibility")
                if let on = person.passkeys {
                    LabeledContent(L("通行密钥", "Passkeys")) {
                        if on { Sign(level: .good) } else { open("com.apple.Passwords-Settings.extension") }
                    }
                }
            } header: {
                Text(L("macOS 的许可", "What macOS allows"))
            } footer: {
                Text(L("前两项由管理员给，对这台 Mac 的所有人有效。通行密钥每个人自己在“自动填充与密码”里打开。",
                       "An administrator allows the first two, for everybody on this Mac. Passkeys are up to each person, under AutoFill & Passwords."))
            }
        }
        .formStyle(.grouped)
        .frame(minWidth: 400, minHeight: 360)
        // Back from System Settings.
        .onReceive(NotificationCenter.default.publisher(for: NSApplication.didBecomeActiveNotification)) { _ in Task { await person.look() } }
    }

    @ViewBuilder private var more: some View {
        key("alt-tab-switch", L("Alt+Tab 切换应用", "Alt+Tab switches apps"), L("和 ⌘Tab 一样。", "Like ⌘Tab."))
        key("alt-backtick-switch", L("Alt+` 切换窗口", "Alt+` switches windows"), L("和 ⌘` 一样。", "Like ⌘`."))
        key("unminimize-on-switch", L("切换时还原最小化的窗口", "Switching restores minimized windows"), L("和 Windows 一样。", "As on Windows."))
        key("alt-space-spotlight", L("Alt+空格 打开聚焦搜索", "Alt+Space opens Spotlight"), L("和 ⌘空格 一样。", "Like ⌘Space."))
        key("alt-q-quit", L("Alt+Q 退出应用", "Alt+Q quits the app"), L("和 ⌘Q 一样。", "Like ⌘Q."))
    }

    private func key(_ option: String, _ what: String, _ more: String) -> some View {
        Toggle(isOn: Binding(get: { person.keys.contains(option) }, set: { person.set(option, $0) })) {
            Text(what)
            Text(more)
        }
    }

    private func permission(_ allowed: Bool, _ what: String, _ pane: String) -> some View {
        LabeledContent(what) {
            if allowed { Sign(level: .good) } else { open("com.apple.settings.PrivacySecurity.extension?" + pane) }
        }
    }

    private func open(_ pane: String) -> some View {
        Button(L("打开系统设置", "Open System Settings")) { NSWorkspace.shared.open(URL(string: "x-apple.systempreferences:" + pane)!) }
    }
}
