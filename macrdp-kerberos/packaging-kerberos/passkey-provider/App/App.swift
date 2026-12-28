import AuthenticationServices
import SwiftUI

/// Holds the passkey provider extension and says whether it is turned on.
@main
struct PasskeysApp: App {
    var body: some Scene {
        Window("macOS RDP Server Passkeys", id: "main") { ContentView() }
            .windowResizability(.contentSize)
    }
}

struct ContentView: View {
    @State private var enabled: Bool?
    @Environment(\.scenePhase) private var phase

    var body: some View {
        VStack(spacing: 14) {
            Image(systemName: enabled == true ? "checkmark.circle.fill" : "person.badge.key.fill")
                .font(.largeTitle).foregroundStyle(enabled == true ? .green : .secondary)
            Text(enabled == true ? "Remote passkeys are on" : "Remote passkeys are off").font(.headline)
            Text("While a Windows computer is connected over remote desktop, websites and apps on this Mac "
                + "can use its Windows Hello or security key.")
                .multilineTextAlignment(.center).fixedSize(horizontal: false, vertical: true)
            Button("Open AutoFill & Passwords Settings") {
                ASSettingsHelper.openCredentialProviderAppSettings { _ in }
            }
        }
        .padding(28).frame(width: 400)
        .task(id: phase) { enabled = await ASCredentialIdentityStore.shared.state().isEnabled }
    }
}
