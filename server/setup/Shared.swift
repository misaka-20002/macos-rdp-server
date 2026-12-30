// What both apps need.
import AppKit
import SwiftUI

/// Chinese or English, as the Mac is set.
func L(_ chinese: String, _ english: String) -> String { isChinese ? chinese : english }
private let isChinese = Locale.preferredLanguages.first?.hasPrefix("zh") == true

/// What the installation puts on this Mac, and where.
enum Installed {
    static let service = "/Library/Application Support/macrdp-main-service"
    static let console = "/Applications/macOS RDP Admin Console.app"
    /// The one for everybody. macOS takes the drivers from it.
    static let app = "/Applications/macOS RDP.app"
    static let passkeys = "/Contents/PlugIns/PasskeyProvider.appex"

    /// The options of the agent, without their "--", for people who haven't chosen their own.
    static var keys: Set<String> {
        let job = NSDictionary(contentsOfFile: "/Library/LaunchAgents/io.github.misaka-20002.macos-rdp-server.agent.plist")
        let options = job?["ProgramArguments"] as? [String] ?? []
        return Set(options.filter { $0.hasPrefix("--") }.map { String($0.dropFirst(2)) })
    }
}

/// What a program printed, and whether it worked.
struct Done {
    let output: String
    let errors: String
    let code: Int32
    var worked: Bool { code == 0 }
}

func run(_ program: String, _ arguments: [String], input: String? = nil) async -> Done {
    await withCheckedContinuation { done in
        DispatchQueue.global().async {
            let process = Process(), output = Pipe(), errors = Pipe()
            process.executableURL = URL(fileURLWithPath: program)
            process.arguments = arguments
            process.standardOutput = output
            process.standardError = errors
            let typed = input.map { _ in Pipe() }
            // It fits into the pipe. Before the program runs, which may not wait for it.
            if let input, let typed {
                process.standardInput = typed
                try? typed.fileHandleForWriting.write(contentsOf: Data(input.utf8))
                try? typed.fileHandleForWriting.close()
            }
            do { try process.run() } catch {
                done.resume(returning: Done(output: "", errors: error.localizedDescription, code: 1))
                return
            }
            // Both are short, so neither pipe fills up while the other one is read.
            let printed = output.fileHandleForReading.readDataToEndOfFile()
            let complained = errors.fileHandleForReading.readDataToEndOfFile()
            process.waitUntilExit()
            done.resume(returning: Done(output: String(decoding: printed, as: UTF8.self),
                                        errors: String(decoding: complained, as: UTF8.self),
                                        code: process.terminationStatus))
        }
    }
}

extension String {
    var trimmed: String { trimmingCharacters(in: .whitespacesAndNewlines) }
}

/// Of a row that is all right, needs a look, or doesn't work.
struct Sign: View {
    enum Level: String, Decodable { case good, note, bad }
    let level: Level

    var body: some View {
        switch level {
        case .good: Image(systemName: "checkmark.circle.fill").foregroundStyle(.green)
        case .note: Image(systemName: "exclamationmark.triangle.fill").foregroundStyle(.yellow)
        case .bad: Image(systemName: "xmark.circle.fill").foregroundStyle(.red)
        }
    }
}

/// An app with one window, that ends with it.
@MainActor
final class OneWindow: NSObject, NSApplicationDelegate {
    private let title: String
    private let size: NSSize
    private let view: AnyView
    private let started: () async -> Void
    private var window: NSWindow?

    init(_ title: String, _ size: NSSize, _ view: some View, started: @escaping () async -> Void = {}) {
        (self.title, self.size, self.view, self.started) = (title, size, AnyView(view), started)
    }

    func run() {
        let app = NSApplication.shared
        app.delegate = self
        app.setActivationPolicy(.regular)
        withExtendedLifetime(self) { app.run() }
    }

    private func make() -> NSWindow {
        let window = NSWindow(contentViewController: NSHostingController(rootView: view))
        window.title = title
        window.styleMask = [.titled, .closable, .miniaturizable, .resizable, .fullSizeContentView]
        window.setContentSize(size)
        return window
    }

    func applicationDidFinishLaunching(_ notification: Notification) {
        NSApp.mainMenu = menu()
        let window = make()
        window.center()
        window.makeKeyAndOrderFront(nil)
        self.window = window
        NSApp.activate(ignoringOtherApps: true)
        Task { await started() }
    }

    func applicationShouldTerminateAfterLastWindowClosed(_ app: NSApplication) -> Bool { true }

    /// Draws the window into a PNG file without showing it, for looking at its layout.
    func render(to path: String) -> Bool {
        _ = NSApplication.shared
        let window = make()
        window.appearance = NSAppearance(named: .aqua)
        RunLoop.current.run(until: Date().addingTimeInterval(1))
        guard let all = window.contentView?.superview, let image = all.bitmapImageRepForCachingDisplay(in: all.bounds) else { return false }
        all.cacheDisplay(in: all.bounds, to: image)
        guard let png = image.representation(using: .png, properties: [:]) else { return false }
        return (try? png.write(to: URL(fileURLWithPath: path))) != nil
    }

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
