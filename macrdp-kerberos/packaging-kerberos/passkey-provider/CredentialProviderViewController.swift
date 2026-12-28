import AuthenticationServices

/// Offers the passkeys of the computer connected over remote desktop (Windows Hello,
/// security keys) to every browser and app on this Mac. The keys and the prompt stay on
/// that computer; nothing secret is stored here.
@MainActor
final class CredentialProviderViewController: ASCredentialProviderViewController {
    private var server: ServerConnection?
    private var hasInterface = true
    private let status = NSTextField(wrappingLabelWithString: "Continue on the connected Windows computer.")

    override func loadView() {
        let title = NSTextField(labelWithString: "Remote passkey")
        title.font = .preferredFont(forTextStyle: .headline)
        let cancel = NSButton(title: "Cancel", target: self, action: #selector(cancelPressed))
        cancel.keyEquivalent = "\u{1b}"
        status.alignment = .center
        let stack = NSStackView(views: [title, status, cancel])
        stack.orientation = .vertical
        stack.spacing = 14
        stack.edgeInsets = NSEdgeInsets(top: 24, left: 24, bottom: 20, right: 24)
        stack.widthAnchor.constraint(equalToConstant: 360).isActive = true
        view = stack
    }

    // MARK: Sign-in

    /// The user picked this provider without a specific passkey.
    override func prepareCredentialList(
        for serviceIdentifiers: [ASCredentialServiceIdentifier],
        requestParameters: ASPasskeyCredentialRequestParameters
    ) {
        signIn(
            rpID: requestParameters.relyingPartyIdentifier, clientDataHash: requestParameters.clientDataHash,
            allowed: requestParameters.allowedCredentials,
            verification: requestParameters.userVerificationPreference, identity: nil)
    }

    override func prepareCredentialList(for serviceIdentifiers: [ASCredentialServiceIdentifier]) {
        fail(.credentialIdentityNotFound) // Passwords only.
    }

    /// The user picked a passkey that `remember` saved. The prompt is on the other
    /// computer, so none is needed here.
    override func provideCredentialWithoutUserInteraction(for credentialRequest: any ASCredentialRequest) {
        hasInterface = false
        signIn(credentialRequest)
    }

    override func prepareInterfaceToProvideCredential(for credentialRequest: any ASCredentialRequest) {
        hasInterface = true
        signIn(credentialRequest)
    }

    private func signIn(_ credentialRequest: any ASCredentialRequest) {
        guard let request = credentialRequest as? ASPasskeyCredentialRequest,
            let identity = request.credentialIdentity as? ASPasskeyCredentialIdentity
        else { return fail(.credentialIdentityNotFound) }
        signIn(
            rpID: identity.relyingPartyIdentifier, clientDataHash: request.clientDataHash,
            allowed: [identity.credentialID], verification: request.userVerificationPreference, identity: identity)
    }

    private func signIn(
        rpID: String, clientDataHash: Data, allowed: [Data],
        verification: ASAuthorizationPublicKeyCredentialUserVerificationPreference,
        identity: ASPasskeyCredentialIdentity?
    ) {
        ask("get", [
            "rpId": rpID, "clientDataHash": clientDataHash.base64URL,
            "allowCredentials": descriptors(allowed), "userVerification": verification.rawValue,
        ]) { [weak self] id, response in
            guard let signature = Data(base64URL: response["signature"]),
                let authenticatorData = Data(base64URL: response["authenticatorData"])
            else { return false }
            let userHandle = Data(base64URL: response["userHandle"]) ?? identity?.userHandle ?? Data()
            if identity == nil, !userHandle.isEmpty {
                self?.remember(ASPasskeyCredentialIdentity(
                    relyingPartyIdentifier: rpID, userName: rpID, credentialID: id, userHandle: userHandle))
            }
            self?.extensionContext.completeAssertionRequest(using: ASPasskeyAssertionCredential(
                userHandle: userHandle, relyingParty: rpID, signature: signature, clientDataHash: clientDataHash,
                authenticatorData: authenticatorData, credentialID: id))
            return true
        }
    }

    // MARK: Registration

    override func prepareInterface(forPasskeyRegistration registrationRequest: any ASCredentialRequest) {
        guard let request = registrationRequest as? ASPasskeyCredentialRequest,
            let identity = request.credentialIdentity as? ASPasskeyCredentialIdentity
        else { return fail(.failed) }
        let rpID = identity.relyingPartyIdentifier
        ask("create", [
            "clientDataHash": request.clientDataHash.base64URL,
            "rp": ["id": rpID, "name": rpID],
            "user": [
                "id": identity.userHandle.base64URL, "name": identity.userName, "displayName": identity.userName,
            ],
            "pubKeyCredParams": request.supportedAlgorithms.map { ["type": "public-key", "alg": $0.rawValue] },
            "excludeCredentials": descriptors((request.excludedCredentials ?? []).map(\.credentialID)),
            "authenticatorSelection": [
                "residentKey": "preferred", "userVerification": request.userVerificationPreference.rawValue,
            ],
            "attestation": "none",
        ]) { [weak self] id, response in
            guard let attestation = Data(base64URL: response["attestationObject"]) else { return false }
            self?.remember(ASPasskeyCredentialIdentity(
                relyingPartyIdentifier: rpID, userName: identity.userName, credentialID: id,
                userHandle: identity.userHandle))
            self?.extensionContext.completeRegistrationRequest(using: ASPasskeyRegistrationCredential(
                relyingParty: rpID, clientDataHash: request.clientDataHash, credentialID: id,
                attestationObject: attestation))
            return true
        }
    }

    // MARK: Common

    private func descriptors(_ ids: [Data]) -> [[String: String]] {
        ids.map { ["type": "public-key", "id": $0.base64URL] }
    }

    /// `complete` gets the credential ID and the response, and says whether it could use them.
    private func ask(
        _ kind: String, _ options: [String: Any], complete: @escaping (Data, [String: Any]) -> Bool
    ) {
        server?.cancel()
        let server = ServerConnection()
        self.server = server
        server.ask(kind, options: options) { [weak self] result in
            switch result {
            case .success(let credential):
                guard let id = Data(base64URL: credential["rawId"]),
                    let response = credential["response"] as? [String: Any], complete(id, response)
                else { self?.fail(.failed); return }
            case .failure(let error):
                NSLog("remote passkey: %@: %@", error.name, error.message)
                switch error.name {
                case "InvalidStateError": self?.fail(.matchedExcludedCredential)
                // The other computer said nothing, so say it here; without a window, ask for one first.
                case ServerConnection.Failure.unavailable where self?.hasInterface == true:
                    self?.status.stringValue = error.message
                case ServerConnection.Failure.unavailable: self?.fail(.userInteractionRequired)
                default: self?.fail(.failed)
                }
            }
        }
    }

    /// Lets macOS suggest this passkey next time. Holds no key, only names and IDs.
    private func remember(_ identity: ASPasskeyCredentialIdentity) {
        Task { try? await ASCredentialIdentityStore.shared.saveCredentialIdentities([identity]) }
    }

    @objc private func cancelPressed() {
        server?.cancel()
        fail(.userCanceled)
    }

    private func fail(_ code: ASExtensionError.Code) {
        extensionContext.cancelRequest(withError: ASExtensionError(code))
    }
}
