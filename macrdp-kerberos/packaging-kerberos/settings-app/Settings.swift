// The server's settings: its command-line arguments, one per line, in a file that start.sh reads.
// Lines this app has no switch for are kept as they are.
import Foundation

struct Settings: Equatable {
    private(set) var lines: [String]

    init(_ text: String) {
        lines = text.split(whereSeparator: \.isNewline).map { $0.trimmingCharacters(in: .whitespaces) }
            .filter { !$0.isEmpty }
    }

    var text: String { lines.map { $0 + "\n" }.joined() }

    /// A flag that is there or not.
    subscript(flag: String) -> Bool {
        get { lines.contains(flag) }
        set {
            if newValue != self[flag] {
                lines.removeAll { $0 == flag }
                if newValue { lines.append(flag) }
            }
        }
    }

    func value(_ name: String) -> String? {
        lines.last { $0.hasPrefix(name + "=") }.map { String($0.dropFirst(name.count + 1)) }
    }

    /// `nil` takes the argument out.
    mutating func set(_ name: String, _ value: String?) {
        let index = lines.firstIndex { $0.hasPrefix(name + "=") }
        lines.removeAll { $0.hasPrefix(name + "=") }
        if let value { lines.insert("\(name)=\(value)", at: min(index ?? lines.count, lines.count)) }
    }

    var bitrate: Double {
        get { value("--bitrate").flatMap(Double.init) ?? 6 }
        set { set("--bitrate", String(Int(newValue))) }
    }

    /// The session's own display, or the Mac's own screen. The server refuses the other arguments without the first.
    var ownDisplay: Bool {
        get { self["--virtual-display"] }
        set {
            self["--virtual-display"] = newValue
            self["--main-display-while-connected"] = newValue
            if !newValue { self[Self.blank] = false }
            if newValue {
                if value("--width") == nil || value("--height") == nil {
                    set("--width", "2880")
                    set("--height", "1920")
                }
                if value("--virtual-display-hidpi") == nil { scaling = .fit }
            } else {
                self["--multi-monitor"] = false
                self["--restore-windows-on-disconnect"] = false
                for name in ["--width", "--height", "--virtual-display-hidpi"] { set(name, nil) }
            }
        }
    }

    private static let blank = "--blank-mac-while-connected"

    /// Control: a display of its own, and the Mac's screens are black. Extend: they stay on. Mirror: the Mac's own screen.
    enum Mode: String, CaseIterable { case control, extend, mirror }

    var mode: Mode {
        get { !ownDisplay ? .mirror : self[Self.blank] ? .control : .extend }
        set {
            // Not when it is already so: that would undo changes made by hand.
            if ownDisplay != (newValue != .mirror) { ownDisplay = newValue != .mirror }
            if newValue == .control { self["--main-display-while-connected"] = true }
            self[Self.blank] = newValue == .control
        }
    }

    /// A password for remote logons only, instead of Kerberos. start.sh passes the password file or the keytab.
    var usesPassword: Bool {
        get { self["--separate-password"] }
        set {
            self["--separate-password"] = newValue
            if !newValue { userName = "" }
        }
    }

    /// That goes with the password; empty is the Mac user's own.
    var userName: String {
        get { value("--username") ?? "" }
        set { set("--username", newValue.isEmpty ? nil : newValue) }
    }

    /// As in the server, src/password_logon.rs.
    static let shortestPassword = 12

    /// The arguments that decide who can sign in.
    static func sameSignIn(_ a: Settings, _ b: Settings) -> Bool {
        a.usesPassword == b.usesPassword && a.userName == b.userName && a.allowedUser == b.allowedUser
            && a.domainController == b.domainController && a.otherNames == b.otherNames
    }

    mutating func takeSignIn(of other: Settings) {
        usesPassword = other.usesPassword
        userName = other.userName
        allowedUser = other.allowedUser
        domainController = other.domainController
        otherNames = other.otherNames
    }

    /// The one account that may log on; empty is the Mac user's own.
    var allowedUser: String {
        get { value("--kerberos-user") ?? "" }
        set { set("--kerberos-user", newValue.isEmpty ? nil : newValue) }
    }

    /// Besides the one in the keytab, separated by commas.
    var otherNames: String {
        get { value("--kerberos-names") ?? "" }
        set { set("--kerberos-names", newValue.isEmpty ? nil : newValue) }
    }

    /// The names as the server reads them; while someone types, they stay as typed.
    mutating func tidy() {
        otherNames = otherNames.split { ",， ".contains($0) }.joined(separator: ",")
        userName = userName.trimmingCharacters(in: .whitespaces)
    }

    /// Empty finds it in DNS.
    var domainController: String {
        get { value("--kerberos-kdc") ?? "" }
        set { set("--kerberos-kdc", newValue.isEmpty ? nil : newValue) }
    }

    /// Minutes without input before a session ends; 0 is no limit.
    var idleLimit: Int {
        get { value("--idle-limit").flatMap(Int.init) ?? 0 }
        set { set("--idle-limit", newValue == 0 ? nil : String(newValue)) }
    }

    enum Scaling: String, CaseIterable { case fit, on, off }

    var scaling: Scaling {
        get { value("--virtual-display-hidpi").flatMap(Scaling.init) ?? .off }
        set { set("--virtual-display-hidpi", newValue == .off ? nil : newValue.rawValue) }
    }

    /// Like Windows: the picture on a reliable tunnel, sound (which has to be AAC for that) on one that may lose some,
    /// and fewer bits when the network can't keep up. Clients that can't do it stay on TCP.
    private static let udpFlags = ["--enable-udp-multitransport", "--udp-migrate-egfx", "--enable-aac",
                                   "--enable-lossy-audio", "--adaptive-bitrate"]

    var udp: Bool {
        get { self["--enable-udp-multitransport"] && self["--udp-migrate-egfx"] }
        set { for flag in Self.udpFlags { self[flag] = newValue } }
    }

    /// The security key answers through the same path as the passkey provider.
    var authenticator: Bool {
        get { self["--webauthn"] }
        set {
            self["--webauthn"] = newValue
            self["--security-key"] = newValue
        }
    }
}
