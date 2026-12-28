# macOS RDP Server

An RDP server for macOS that signs people in with Kerberos. The Mac is a service in Active Directory
(`TERMSRV/<Mac's DNS name>`): the client brings a ticket from the domain controller, and the Mac checks it
with its keytab. No password is typed or stored for the RDP logon, and `mstsc /remoteGuard` works, so
Windows Hello for Business sign-ins do too.

**Work in progress.** There are no releases yet, and settings may change.

| Feature | Status |
| --- | --- |
| The client's Windows Hello or security key, for sites open on the Mac | Works in Safari and Edge |
| The client's USB devices on the Mac (`--enable-usb-redirection`) | WIP: the code comes from macrdp, but it needs Apple's `com.apple.developer.usb.host-controller-interface` entitlement, which this project doesn't have. Not tested here. |

## Layout

| Folder | What it is | Based on |
| --- | --- | --- |
| `macrdp-kerberos` | The server and the app | [clintcan/macrdp](https://github.com/clintcan/macrdp) `125e4fb` |
| `ironrdp-kerberos` | The RDP protocol | [clintcan/IronRDP](https://github.com/clintcan/IronRDP) `85e4fa1d`, a fork of [Devolutions/IronRDP](https://github.com/Devolutions/IronRDP) |
| `sspi-kerberos` | CredSSP and Kerberos | [Devolutions/sspi-rs](https://github.com/Devolutions/sspi-rs) `53467da` |

The first commit is those three projects unmodified, so `git diff <first commit>` shows this project's
changes.

## Build

```bash
cd macrdp-kerberos && cargo build --release
```

`macrdp-kerberos/packaging-kerberos/make-app.sh` builds, signs and installs
`/Applications/macOS RDP Server.app`, **replacing the installed one**; `STAGE_ONLY=1` only builds and signs.
It needs Xcode and a paid Apple Developer account's signing certificate, because the app contains a passkey
provider, a driver for a virtual security key (`--security-key`, tested with Windows Hello in Safari and Edge) and a
camera extension; `PASSKEYS=0` leaves them out.

`macrdp-kerberos/packaging-kerberos/start.sh` restarts the installed app. It reads the keytab and the TLS
certificate from `~/Library/Application Support/macOS RDP Server/` (`macrdp.keytab` and `cert/`).
`start-at-login.sh` next to it makes the app start at every login (`start-at-login.sh off` undoes it). With FileVault
on, the disk must be unlocked after a restart before anyone can log in.

With `--client-display`, which `start.sh` uses, the client decides the frame rate and pointer size too. RDP
does not carry a refresh rate, so to state one add `alternate shell:s:fps=144` to the `.rdp` file; without it
the rate is what the Mac's display and encoder allow at the client's resolution.

Opening the app shows its settings, which also sit in the menu bar while the server runs: the switches for what is
described here, starting and stopping, and what macOS has yet to allow. They are saved as the server's arguments in
`~/Library/Application Support/macOS RDP Server/arguments`, which `start.sh` reads.

The keytab, the allowed account, the domain controller and more names to connect to can be changed there too. Another
name needs a DNS record and `setspn -S TERMSRV/<name> <account>` for the account of the keytab; the keytab stays.
New sign-in settings are checked first, and the previous ones come back unless someone signs in with the new ones
within 10 minutes. This only works while the settings app keeps running. The keytab before stays next to the new one
as `macrdp.keytab.previous`.

Without `--kerberos-user`, the account that Platform SSO linked to the Mac user is allowed. That is the Entra user
name; where the account in Active Directory has another name or realm, state it as `--kerberos-user user@REALM`.

For passkeys in Edge without the security key driver, open `edge://extensions`, turn on developer mode and load
`/Applications/macOS RDP Server.app/Contents/Resources/edge-extension`; the server tells Edge which program it runs.
The extension's and the passkey provider's requests come over a socket that accepts no other program. The virtual
security key is open to every browser and app, like a real one, so check the site that the prompt on the client shows.

`start.sh` also gives the session a virtual display of its own, at the client's resolution, with the largest
scaling (up to 2x) that leaves room for 1440x900 points, on each of the client's monitors. While a
client is connected it is the main display, with the menu bar and the Dock; the Mac's own screen stays on. With
`--client-display` it runs at the refresh rate of the Mac's display.

It also accepts the client's drives, camera and microphone, which the client has to offer (`drivestoredirect:s:*`,
`camerastoredirect:s:*` and `audiocapturemode:i:1` in the `.rdp` file). The camera and the microphone are
extensions inside the app, which macOS asks to allow once each. Only the server can feed the microphone. Like the
security key, its driver has Apple's development entitlements, so it runs only on Macs registered in the developer
account that signed it.

**The keytab is as good as a password. Never commit it.**

## Test

```bash
(cd macrdp-kerberos && cargo test --bin macrdp)
(cd sspi-kerberos && cargo test -p sspi --features network_client,__test-data)
```

## License

MIT OR Apache-2.0, like the projects it is based on. See `LICENSE-MIT` and `LICENSE-APACHE`, and the license
files in each folder for their copyright notices.
