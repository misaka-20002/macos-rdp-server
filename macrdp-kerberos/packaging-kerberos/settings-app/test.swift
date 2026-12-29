// build.sh compiles this with Settings.swift and runs it.
import Foundation

@main
enum Test {
    static func main() throws {
        let text = try String(contentsOfFile: CommandLine.arguments[1], encoding: .utf8)
        let original = Settings(text)
        precondition(original.text == text, "an untouched file stays the same")
        precondition(original.bitrate == 20 && original.ownDisplay && original.scaling == .fit && original.authenticator)

        var settings = original
        settings["--multi-monitor"] = false
        precondition(!settings.lines.contains("--multi-monitor"))
        settings["--multi-monitor"] = true
        settings["--multi-monitor"] = true
        precondition(Set(settings.lines) == Set(original.lines) && settings.lines.count == original.lines.count)

        // Without its own display, nothing is left that the server refuses without one.
        settings.ownDisplay = false
        for line in settings.lines {
            precondition(!line.contains("virtual-display") && !line.contains("main-display") && line != "--multi-monitor"
                && !line.hasPrefix("--width") && !line.hasPrefix("--height"), line)
        }
        settings.ownDisplay = true
        precondition(settings.scaling == .fit && settings.value("--width") == "2880")
        settings.scaling = .off
        precondition(settings.value("--virtual-display-hidpi") == nil && settings.scaling == .off)

        // Only the black screens differ between control and extend.
        precondition(original.mode == .extend)
        settings = original
        settings.mode = .control
        precondition(settings.mode == .control && Set(settings.lines).subtracting(original.lines) == ["--blank-mac-while-connected"])
        settings.mode = .extend
        precondition(settings == original)
        settings.mode = .control
        settings.mode = .mirror
        precondition(settings.mode == .mirror && !settings["--blank-mac-while-connected"] && !settings.ownDisplay)
        settings.mode = .control
        precondition(settings.ownDisplay && settings["--main-display-while-connected"] && settings["--blank-mac-while-connected"])

        settings = original
        settings.udp = true
        precondition(settings.udp && settings["--enable-lossy-audio"] && settings["--enable-aac"])
        settings.udp = false
        precondition(settings == original)
        settings.allowedUser = "someone@EXAMPLE.COM"
        let kerberos = settings
        settings.usesPassword = true
        settings.userName = " someone "
        settings.tidy()
        precondition(settings.value("--username") == "someone" && !Settings.sameSignIn(settings, kerberos))
        settings.takeSignIn(of: kerberos)
        precondition(settings == kerberos && Settings.sameSignIn(settings, kerberos))

        settings.idleLimit = 30
        precondition(settings.value("--idle-limit") == "30")
        settings.idleLimit = 0
        precondition(settings.value("--idle-limit") == nil && settings.idleLimit == 0)
        settings.bitrate = 35
        settings.authenticator = false
        precondition(settings.lines.filter { $0.hasPrefix("--bitrate") } == ["--bitrate=35"])
        precondition(!settings["--security-key"])
        settings.allowedUser = "someone@EXAMPLE.COM"
        precondition(settings.value("--kerberos-user") == "someone@EXAMPLE.COM")
        settings.otherNames = "mac, mac.example.com，"
        settings.tidy()
        precondition(settings.value("--kerberos-names") == "mac,mac.example.com")
        settings.otherNames = ""
        precondition(settings.value("--kerberos-names") == nil)
        settings.allowedUser = ""
        precondition(settings.value("--kerberos-user") == nil)
        // Arguments without a switch here survive.
        settings = Settings(" --fps=90 \n\n--stretch\n")
        settings.bitrate = 10
        precondition(settings.text == "--fps=90\n--stretch\n--bitrate=10\n")
        print("settings app: ok")
    }
}
