// The window that looks after the main service of this Mac: installs it, says what is wrong, and lets people in. It
// does nothing by itself: service.sh does the work, and the manager knows what is wrong.
import AppKit
import SwiftUI

@main
@MainActor
enum Main {
    static let delegate = Delegate()

    static func main() {
        let arguments = CommandLine.arguments
        if arguments.count > 2, arguments[1] == "--render" { exit(render(to: arguments[2], joined: arguments.contains("--joined"))) }
        if arguments.count > 3, arguments[1] == "--driver" { DriverRequest.run(arguments[2], arguments[3]) }
        let app = NSApplication.shared
        app.delegate = delegate
        app.setActivationPolicy(.regular)
        app.run()
    }

    /// Draws the window with sample values into a PNG file, for looking at its layout.
    static func render(to path: String, joined: Bool) -> Int32 {
        _ = NSApplication.shared
        let service = Service(sample: [
            Finding(.good, "Waiting for clients on port 3389", more: "Clients can use these names: mac.example.com"),
            Finding(.bad, "No domain controller of EXAMPLE.COM answers", more: "Check the network, and that this Mac uses the DNS server of the domain."),
            Finding(.good, "ann (ann@EXAMPLE.COM) can connect"),
            Finding(.note, "bob (bob@EXAMPLE.COM) can connect, but has to type the Mac's password each time",
                    more: "A login card for the account does it for them.", fix: ["pair", "bob"]),
        ], joined: joined)
        let host = NSHostingView(rootView: SetupView(service: service))
        host.frame = NSRect(x: 0, y: 0, width: 560, height: 1700)
        let window = NSWindow(contentRect: host.frame, styleMask: .borderless, backing: .buffered, defer: false)
        window.appearance = NSAppearance(named: .aqua)
        window.contentView = host
        RunLoop.current.run(until: Date().addingTimeInterval(1))
        guard let image = host.bitmapImageRepForCachingDisplay(in: host.bounds) else { return 1 }
        host.cacheDisplay(in: host.bounds, to: image)
        let png = image.representation(using: .png, properties: [:])
        return (try? png?.write(to: URL(fileURLWithPath: path))) == nil ? 1 : 0
    }
}

@MainActor
final class Delegate: NSObject, NSApplicationDelegate {
    private let service = Service()
    private var window: NSWindow?

    func applicationDidFinishLaunching(_ notification: Notification) {
        NSApp.mainMenu = menu()
        let window = NSWindow(contentViewController: NSHostingController(rootView: SetupView(service: service)))
        window.title = "macOS RDP Server"
        window.styleMask = [.titled, .closable, .miniaturizable, .resizable]
        window.setContentSize(NSSize(width: 560, height: 700))
        window.center()
        window.makeKeyAndOrderFront(nil)
        self.window = window
        NSApp.activate(ignoringOtherApps: true)
        Task { await service.check() }
    }

    func applicationShouldTerminateAfterLastWindowClosed(_ app: NSApplication) -> Bool { true }

    /// Without it, Cmd-V doesn't work in the text fields.
    private func menu() -> NSMenu {
        let main = NSMenu()
        let app = NSMenu()
        app.addItem(withTitle: L("退出", "Quit"), action: #selector(NSApplication.terminate), keyEquivalent: "q")
        let edit = NSMenu(title: L("编辑", "Edit"))
        edit.addItem(withTitle: L("剪切", "Cut"), action: #selector(NSText.cut), keyEquivalent: "x")
        edit.addItem(withTitle: L("拷贝", "Copy"), action: #selector(NSText.copy(_:)), keyEquivalent: "c")
        edit.addItem(withTitle: L("粘贴", "Paste"), action: #selector(NSText.paste), keyEquivalent: "v")
        edit.addItem(withTitle: L("全选", "Select All"), action: #selector(NSText.selectAll), keyEquivalent: "a")
        for menu in [app, edit] {
            let item = NSMenuItem()
            item.submenu = menu
            main.addItem(item)
        }
        return main
    }
}
