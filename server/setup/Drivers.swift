import Foundation
import SystemExtensions

/// What the client's devices need inside macOS. Each is on its own: without one, the rest works.
enum Driver: String, CaseIterable {
    case microphone, camera, passkeys

    enum State { case on, waiting, off }

    var name: String {
        switch self {
        case .microphone: L("扬声器和麦克风", "Speaker and microphone")
        case .camera: L("摄像头", "Camera")
        case .passkeys: L("通行密钥", "Passkeys")
        }
    }

    /// Where the user allows it in System Settings.
    var settings: URL {
        URL(string: "x-apple.systempreferences:" + (self == .passkeys ? "com.apple.Passwords-Settings.extension"
                                                        : "com.apple.LoginItems-Settings.extension"))!
    }

    /// As systemextensionsctl and pluginkit list it.
    static func states(extensions: String, plugIns: String, app: String) -> [Driver: State] {
        var states: [Driver: State] = [:]
        for line in extensions.split(separator: "\n") {
            for driver in [Driver.microphone, .camera] where line.contains("\(app).\(driver.rawValue) (") {
                if line.contains("[activated enabled]") {
                    states[driver] = .on
                } else if line.contains("waiting for user"), states[driver] == nil {
                    states[driver] = .waiting
                }
            }
        }
        // The user turns it on, and there is nothing to install.
        states[.passkeys] = plugIns.split(separator: "\n").contains { $0.hasPrefix("+") } ? .on : .waiting
        return states
    }
}

/// Installs or removes one: `Setup --driver install|remove camera|microphone`. macOS only takes this from an app in
/// /Applications that has the driver inside. Ends with 0 when it is done, 2 if the Mac has to restart first, and otherwise
/// 1, having said why.
final class DriverRequest: NSObject, OSSystemExtensionRequestDelegate {
    static func run(_ action: String, _ driver: String) -> Never {
        let identifier = "\(Bundle.main.bundleIdentifier ?? "").\(driver)"
        let delegate = DriverRequest()
        let request = action == "remove"
            ? OSSystemExtensionRequest.deactivationRequest(forExtensionWithIdentifier: identifier, queue: .main)
            : OSSystemExtensionRequest.activationRequest(forExtensionWithIdentifier: identifier, queue: .main)
        request.delegate = delegate
        OSSystemExtensionManager.shared.submitRequest(request)
        DispatchQueue.main.asyncAfter(deadline: .now() + 600) { end(1, L("没有人在系统设置里允许它。", "Nobody allowed it in System Settings.")) }
        withExtendedLifetime(delegate) { dispatchMain() }
    }

    private static func end(_ code: Int32, _ why: String = "") -> Never {
        FileHandle.standardError.write(Data(why.utf8))
        exit(code)
    }

    func request(_ request: OSSystemExtensionRequest, actionForReplacingExtension existing: OSSystemExtensionProperties,
                 withExtension ext: OSSystemExtensionProperties) -> OSSystemExtensionRequest.ReplacementAction { .replace }

    /// The window says so.
    func requestNeedsUserApproval(_ request: OSSystemExtensionRequest) {}

    func request(_ request: OSSystemExtensionRequest, didFinishWithResult result: OSSystemExtensionRequest.Result) {
        Self.end(result == .completed ? 0 : 2)
    }

    func request(_ request: OSSystemExtensionRequest, didFailWithError error: Error) {
        let error = error as NSError
        Self.end(1, "\(error.localizedDescription) (\(error.domain) \(error.code))")
    }
}
