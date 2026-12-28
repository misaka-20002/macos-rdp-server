// The menu bar item and window that manage "macOS RDP Server". The server runs on its own; quitting this
// app leaves it running.
import AppKit
import SwiftUI

@main
@MainActor
enum Main {
    static let delegate = AppDelegate()

    static func main() {
        let arguments = CommandLine.arguments
        if arguments.count > 2, arguments[1] == "--render" { exit(render(to: arguments[2], password: arguments.contains("--password"))) }
        NSApplication.shared.delegate = delegate
        NSApplication.shared.setActivationPolicy(.accessory)
        NSApplication.shared.run()
    }

    /// Draw the window with sample values into a PNG file, for checking its layout and for the documentation.
    static func render(to path: String, password: Bool) -> Int32 {
        _ = NSApplication.shared
        let sample = Server.Status(
            pid: 1, address: "192.0.2.10:3389", stats: Stats(connected: true, width: 2880, height: 1920, fps: 60, rtt_ms: 4, mac_screens_black: true),
            permissions: Permissions(pid: 1, screen: true, accessibility: true),
            plugIns: [.securityKey: .on, .camera: .on, .microphone: .waiting], startsAtLogin: true,
            signIn: SignIn(host: "mac.example.com", realm: "EXAMPLE.COM", allowed: "someone@EXAMPLE.COM", kvno: 3),
            logon: Logon(time: Date(timeIntervalSince1970: 1_798_434_054), account: "someone@EXAMPLE.COM", accepted: true),
            certificateEnds: "Dec 24 20:37:14 2036 GMT")
        let server = Server(sample: sample)
        server.saved["--enable-camera-redirection"] = false
        server.saved.mode = .control
        server.saved.usesPassword = password
        server.hasPassword = true
        if password { server.managed = ["SignIn", "Mode", "Drives"] }
        server.draft = server.saved
        let view = SettingsView(server: server).environment(\.controlActiveState, .key)
        let host = NSHostingView(rootView: view)
        host.frame = NSRect(x: 0, y: 0, width: 560, height: 1760)
        let window = KeyWindow(contentRect: host.frame, styleMask: .borderless, backing: .buffered, defer: false)
        window.appearance = NSAppearance(named: .aqua)
        window.contentView = host
        RunLoop.current.run(until: Date().addingTimeInterval(1))
        guard let image = host.bitmapImageRepForCachingDisplay(in: host.bounds) else { return 1 }
        host.cacheDisplay(in: host.bounds, to: image)
        let png = image.representation(using: .png, properties: [:])
        return (try? png?.write(to: URL(fileURLWithPath: path))) == nil ? 1 : 0
    }
}

/// Switches are grey in a window that isn't key, which one that is never shown can't be.
private final class KeyWindow: NSWindow {
    override var isKeyWindow: Bool { true }
}

@MainActor
final class AppDelegate: NSObject, NSApplicationDelegate, NSWindowDelegate, NSMenuDelegate {
    private let server = Server()
    private let item = NSStatusBar.system.statusItem(withLength: NSStatusItem.squareLength)
    private var window: NSWindow?
    private var timer: Timer?

    func applicationDidFinishLaunching(_ notification: Notification) {
        item.button?.image = NSImage(systemSymbolName: "display", accessibilityDescription: "macOS RDP Server")
        let menu = NSMenu()
        menu.delegate = self
        item.menu = menu
        // Opening the server's app while it runs only brings the server to the front, which has no window.
        NSWorkspace.shared.notificationCenter.addObserver(
            forName: NSWorkspace.didActivateApplicationNotification, object: nil, queue: .main) { [weak self] note in
            let app = note.userInfo?[NSWorkspace.applicationUserInfoKey] as? NSRunningApplication
            if app?.bundleIdentifier == Paths.appID { MainActor.assumeIsolated { self?.show() } }
        }
        Task { await server.refresh() }
        if !CommandLine.arguments.contains("--background") { show() }
    }

    func applicationShouldHandleReopen(_ app: NSApplication, hasVisibleWindows: Bool) -> Bool {
        show()
        return false
    }

    func menuNeedsUpdate(_ menu: NSMenu) {
        menu.removeAllItems()
        let status = server.status
        menu.addItem(withTitle: status.pid == nil ? L("已停止", "Stopped")
            : status.stats.connected ? L("正在运行，有连接", "Running, connected") : L("正在运行", "Running"), action: nil, keyEquivalent: "")
        menu.addItem(.separator())
        menu.addItem(withTitle: L("设置…", "Settings…"), action: #selector(show), keyEquivalent: ",").target = self
        menu.addItem(withTitle: L("隐藏这个图标", "Hide This Icon"), action: #selector(NSApplication.terminate), keyEquivalent: "")
        Task { await server.refresh() }
    }

    @objc func show() {
        if window == nil {
            let window = NSWindow(contentViewController: NSHostingController(rootView: SettingsView(server: server)))
            window.title = "macOS RDP Server"
            window.styleMask = [.titled, .closable, .miniaturizable, .resizable]
            window.setContentSize(NSSize(width: 560, height: 720))
            window.isReleasedWhenClosed = false
            window.delegate = self
            window.center()
            self.window = window
        }
        NSApp.setActivationPolicy(.regular)
        NSApp.activate(ignoringOtherApps: true)
        window?.makeKeyAndOrderFront(nil)
        timer?.invalidate()
        timer = Timer.scheduledTimer(withTimeInterval: 3, repeats: true) { [weak self] _ in
            MainActor.assumeIsolated {
                guard let self, !self.server.busy else { return }
                Task { await self.server.refresh() }
            }
        }
        Task { await server.refresh() }
    }

    func windowWillClose(_ notification: Notification) {
        timer?.invalidate()
        NSApp.setActivationPolicy(.accessory)
    }
}
