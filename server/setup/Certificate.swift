// The certificate that clients see before anybody logs on: this Mac signs it itself, until somebody chooses another one.
// ../service.sh gives it to the service (connection/src/certificate.rs), which alone can read its key.
import SwiftUI
import UniformTypeIdentifiers

struct CertificateSection: View {
    @ObservedObject var service: Service
    @State private var file: URL?
    @State private var password = ""

    var body: some View {
        Section {
            LabeledContent(L("现在用的", "In use")) {
                Text(service.usesCertificate ? L("自己选的证书", "The one you chose") : L("这台 Mac 自己签名的", "Signed by this Mac itself"))
            }
            if let file {
                LabeledContent(L("换成", "Change to")) { Text(file.lastPathComponent) }
                if ["pfx", "p12"].contains(file.pathExtension.lowercased()) {
                    SecureField(L("文件的密码", "Password of the file"), text: $password)
                }
                HStack {
                    Button(L("取消", "Cancel")) { clear() }
                    Spacer()
                    Button(L("换上…", "Use It…")) { Task { if await service.useCertificate(file, password) { clear() } } }
                        .buttonStyle(.borderedProminent)
                }
            } else {
                HStack {
                    Button(L("生成请求…", "Make a Request…")) { Task { await service.requestCertificate() } }
                    Spacer()
                    if service.usesCertificate {
                        Button(L("改回自己签名的…", "Go Back to This Mac's Own…")) { Task { await service.install(also: ["--certificate", "self"]) } }
                    }
                    Button(L("选择文件…", "Choose a File…")) { choose() }
                }
            }
        } header: {
            Text(L("证书", "Certificate"))
        } footer: {
            Text(L("可以选带私钥的 .pfx 或 .p12，也可以先生成请求，交给域的证书颁发机构，再选它发回来的证书；这样私钥不离开这台 Mac。",
                   "Choose a .pfx or .p12 file with its private key. Or make a request, have the domain's certificate authority issue the certificate, and choose that: the private key then never leaves this Mac.")
                + "\n" + ConsoleView.disconnects)
        }
    }

    private func clear() { (file, password) = (nil, "") }

    private func choose() {
        let panel = NSOpenPanel()
        panel.allowedContentTypes = ["pfx", "p12", "cer", "crt", "der", "pem"].compactMap { UTType(filenameExtension: $0) }
        if panel.runModal() == .OK { (file, password) = (panel.url, "") }
    }
}

extension Service {
    func useCertificate(_ file: URL, _ password: String) async -> Bool {
        let copies: [URL?]
        do {
            // Only this app may read what was chosen in it.
            copies = [privateFile(try Data(contentsOf: file)), privateFile(Data(password.utf8))]
        } catch {
            trouble = error.localizedDescription
            return false
        }
        defer { copies.compactMap { $0 }.forEach { try? FileManager.default.removeItem(at: $0) } }
        guard let certificate = copies[0], let secret = copies[1] else { return false }
        return await install(also: ["--certificate", certificate.path, "--certificate-password", secret.path])
    }

    func requestCertificate() async {
        guard let said = privateFile(Data()) else { return }
        defer { try? FileManager.default.removeItem(at: said) }
        guard await does(L("正在生成请求…", "Making the request…"), Installed.service, ["request"], output: said) else { return }
        let panel = NSSavePanel()
        panel.nameFieldStringValue = "macOS RDP.csr"
        guard panel.runModal() == .OK, let file = panel.url else { return }
        do { try Data(contentsOf: said).write(to: file) } catch { trouble = error.localizedDescription }
    }

    /// As connection/src/certificate.rs says it.
    static func explainedCertificate(_ errors: String) -> String? {
        let known = [
            ("the password of the file is wrong", L("文件的密码不对。", "The password of the file is wrong.")),
            ("the file has no key", L("这个文件里没有私钥。重新导出证书，并选“导出私钥”。", "The file has no private key. Export the certificate again, with its private key.")),
            ("the certificate comes without its key", L("这张证书不带私钥，这台 Mac 也没有生成过请求。", "The certificate comes without its private key, and this Mac has made no request.")),
            ("the key doesn't belong to the certificate", L("这张证书不是为这台 Mac 的请求签发的，或者私钥和它不配。", "The certificate wasn't issued for this Mac's request, or the private key isn't its own.")),
            ("the certificate has expired", L("这张证书已经过期。", "The certificate has expired.")),
            ("the certificate isn't valid yet", L("这张证书还没有生效。", "The certificate isn't valid yet.")),
            ("the certificate isn't for servers", L("这张证书不能用于服务器：它的用途里要有“服务器身份验证”。", "The certificate isn't for servers: its purposes have to include Server Authentication.")),
            ("this isn't a certificate", L("这不是证书，也不是 .pfx 文件。", "This is neither a certificate nor a .pfx file.")),
            ("no names for clients yet", L("先填“客户端用的名字”，再应用设置。", "Enter the names for clients first, and apply.")),
        ]
        return known.first { errors.contains($0.0) }?.1
    }
}
