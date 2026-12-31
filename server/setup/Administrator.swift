// What only an administrator may do. macOS asks for one in its own window, on behalf of this app, which never sees the
// password. The app then starts itself as root for this one thing.
import AppKit
import Security

enum Administrator {
    static let option = "--as-root"

    /// Runs this as root once an administrator agrees, with what it prints added to `output`. Nil is Cancel.
    static func run(_ command: [String], output: URL?, why: String) async -> Done? {
        let done = await withCheckedContinuation { done in
            DispatchQueue.global().async { done.resume(returning: ask(command, output, why)) }
        }
        return done
    }

    private static func ask(_ command: [String], _ output: URL?, _ why: String) -> Done? {
        var reference: AuthorizationRef?
        var status = AuthorizationCreate(nil, nil, [], &reference)
        guard status == errAuthorizationSuccess, let reference else { return failed(status) }
        // The next thing asks again.
        defer { AuthorizationFree(reference, [.destroyRights]) }
        status = allow(reference, why)
        // The keyboard goes back to the console.
        DispatchQueue.main.async { NSApp.activate(ignoringOtherApps: true) }
        if status == errAuthorizationCanceled { return nil }
        guard status == errAuthorizationSuccess else { return failed(status) }

        // Deprecated, but the other way is a helper that stays on the Mac, and that people have to allow in System
        // Settings before the first installation. Swift doesn't have it.
        typealias Execute = @convention(c) (AuthorizationRef, UnsafePointer<CChar>, AuthorizationFlags,
                                            UnsafePointer<UnsafeMutablePointer<CChar>?>, UnsafeMutablePointer<UnsafeMutablePointer<FILE>?>) -> OSStatus
        guard let symbol = dlsym(dlopen("/System/Library/Frameworks/Security.framework/Security", RTLD_NOW), "AuthorizationExecuteWithPrivileges"),
              let program = Bundle.main.executablePath else { return failed(errAuthorizationToolExecuteFailure) }
        var arguments = ([option, output?.path ?? "/dev/null"] + command).map { strdup($0) } + [nil]
        defer { arguments.forEach { free($0) } }
        var pipe: UnsafeMutablePointer<FILE>?
        status = unsafeBitCast(symbol, to: Execute.self)(reference, program, [], &arguments, &pipe)
        guard status == errAuthorizationSuccess, let pipe else { return failed(status) }
        defer { fclose(pipe) }
        var said = Data(), part = [UInt8](repeating: 0, count: 4096)
        while case let count = fread(&part, 1, part.count, pipe), count > 0 { said.append(contentsOf: part[..<count]) }
        // The exit code is in the last line.
        let lines = String(decoding: said, as: UTF8.self).split(separator: "\n", omittingEmptySubsequences: false)
        let code = lines.last.flatMap { Int32($0) }
        return Done(output: "", errors: lines.dropLast(code == nil ? 0 : 1).joined(separator: "\n"), code: code ?? 1)
    }

    private static func allow(_ reference: AuthorizationRef, _ why: String) -> OSStatus {
        kAuthorizationRightExecute.withCString { right in
            kAuthorizationEnvironmentPrompt.withCString { prompt in
                why.withCString { text in
                    var right = AuthorizationItem(name: right, valueLength: 0, value: nil, flags: 0)
                    var prompt = AuthorizationItem(name: prompt, valueLength: strlen(text), value: UnsafeMutableRawPointer(mutating: text), flags: 0)
                    return withUnsafeMutablePointer(to: &right) { right in
                        withUnsafeMutablePointer(to: &prompt) { prompt in
                            var rights = AuthorizationRights(count: 1, items: right)
                            var environment = AuthorizationEnvironment(count: 1, items: prompt)
                            return AuthorizationCopyRights(reference, &rights, &environment, [.interactionAllowed, .extendRights, .preAuthorize], nil)
                        }
                    }
                }
            }
        }
    }

    private static func failed(_ status: OSStatus) -> Done {
        let why = SecCopyErrorMessageString(status, nil) as String? ?? ""
        return Done(output: "", errors: L("macOS 没有给管理员权限：", "macOS didn't give the rights of an administrator: ") + "\(why) (\(status))", code: 1)
    }

    /// The part that is root: `arguments` are the file for the output, and the command.
    static func work(_ arguments: [String]) -> Int32 {
        // macOS makes only the effective user root, and bash gives that up.
        guard geteuid() == 0, arguments.count > 1, initgroups("root", 0) == 0, setgid(0) == 0, setuid(0) == 0,
              let output = FileHandle(forWritingAtPath: arguments[0]) else { return 1 }
        _ = try? output.seekToEnd()
        let process = Process()
        process.executableURL = URL(fileURLWithPath: arguments[1])
        process.arguments = Array(arguments[2...])
        process.environment = ["PATH": "/usr/bin:/bin:/usr/sbin:/sbin"]
        process.standardInput = FileHandle.nullDevice
        process.standardOutput = output
        // The console reads this end.
        process.standardError = FileHandle.standardOutput
        var code: Int32 = 1
        do {
            try process.run()
            process.waitUntilExit()
            code = process.terminationStatus
        } catch {
            FileHandle.standardOutput.write(Data(error.localizedDescription.utf8))
        }
        FileHandle.standardOutput.write(Data("\n\(code)".utf8))
        return code
    }
}
