import Foundation
import Network

/// One request to macOS RDP Server over its WebAuthn socket (see src/webauthn.rs):
/// a JSON object per line. Closing the connection cancels the prompt on the client.
@MainActor
final class ServerConnection {
    struct Failure: LocalizedError {
        /// Nothing was asked: there is no server, or no client that can answer.
        static let unavailable = "Unavailable"
        let name: String
        let message: String
        var errorDescription: String? { message }
    }

    private let connection: NWConnection
    private var buffer = Data()
    private var finish: ((Result<[String: Any], Failure>) -> Void)?

    init() {
        // In the sandbox, NSHomeDirectory() is the container.
        let home = String(cString: getpwuid(getuid()).pointee.pw_dir)
        let path = home + "/Library/Application Support/macrdp/webauthn.sock"
        connection = NWConnection(to: .unix(path: path), using: .tcp)
    }

    /// `kind` is "create" or "get". `finish` runs once, unless cancelled first.
    func ask(_ kind: String, options: [String: Any], finish: @escaping (Result<[String: Any], Failure>) -> Void) {
        self.finish = finish
        let request: [String: Any] = ["type": kind, "id": 1, "options": options]
        guard var line = try? JSONSerialization.data(withJSONObject: request) else {
            return end(.failure(Failure(name: "UnknownError", message: "The request could not be encoded.")))
        }
        line.append(0x0A)
        connection.stateUpdateHandler = { [weak self] state in
            MainActor.assumeIsolated {
                switch state {
                case .failed, .waiting: self?.unreachable()
                default: break
                }
            }
        }
        connection.start(queue: .main)
        receive(request: line)
    }

    func cancel() {
        finish = nil
        connection.cancel()
    }

    private func unreachable() {
        end(.failure(Failure(name: Failure.unavailable, message: "macOS RDP Server could not be reached.")))
    }

    private func end(_ result: Result<[String: Any], Failure>) {
        let finish = self.finish
        cancel()
        finish?(result)
    }

    private func receive(request: Data) {
        connection.receive(minimumIncompleteLength: 1, maximumLength: 1 << 20) { [weak self] data, _, done, error in
            MainActor.assumeIsolated {
                guard let self, self.finish != nil else { return }
                self.buffer.append(data ?? Data())
                while let newline = self.buffer.firstIndex(of: 0x0A) {
                    let line = Data(self.buffer[..<newline])
                    self.buffer = Data(self.buffer[self.buffer.index(after: newline)...])
                    self.handle(line, request: request)
                    if self.finish == nil { return }
                }
                if done || error != nil { return self.unreachable() }
                self.receive(request: request)
            }
        }
    }

    private var asked = false

    private func handle(_ line: Data, request: Data) {
        guard let message = try? JSONSerialization.jsonObject(with: line) as? [String: Any] else { return }
        switch message["type"] as? String {
        case "state":
            // The server says first whether a client with WebAuthn is connected.
            guard message["active"] as? Bool == true else {
                return end(.failure(Failure(
                    name: Failure.unavailable, message: "No Windows computer with Windows Hello is connected.")))
            }
            if !asked {
                asked = true
                connection.send(content: request, completion: .contentProcessed { _ in })
            }
        case "result":
            if let result = message["result"] as? [String: Any] {
                end(.success(result))
            } else {
                let error = message["error"] as? [String: Any]
                end(.failure(Failure(
                    name: error?["name"] as? String ?? "UnknownError",
                    message: error?["message"] as? String ?? "The connected computer gave no answer.")))
            }
        default: break
        }
    }
}

extension Data {
    var base64URL: String {
        base64EncodedString().replacingOccurrences(of: "+", with: "-")
            .replacingOccurrences(of: "/", with: "_").replacingOccurrences(of: "=", with: "")
    }

    init?(base64URL: Any?) {
        guard var s = base64URL as? String else { return nil }
        s = s.replacingOccurrences(of: "-", with: "+").replacingOccurrences(of: "_", with: "/")
        self.init(base64Encoded: s + String(repeating: "=", count: (4 - s.count % 4) % 4))
    }
}
