# macOS RDP Server

An RDP server for macOS that signs people in with Kerberos. The Mac is a service in Active Directory
(`TERMSRV/<Mac's DNS name>`): the client brings a ticket from the domain controller, and the Mac checks it
with its keytab. No password is typed or stored for the RDP logon, and `mstsc /remoteGuard` works, so
Windows Hello for Business sign-ins do too.

## Layout

| Folder | What it is | Based on |
| --- | --- | --- |
| `macrdp-kerberos` | The server and the app | [clintcan/macrdp](https://github.com/clintcan/macrdp) `125e4fb` |
| `ironrdp-kerberos` | The RDP protocol | [clintcan/IronRDP](https://github.com/clintcan/IronRDP) `85e4fa1d`, a fork of [Devolutions/IronRDP](https://github.com/Devolutions/IronRDP) |
| `sspi-kerberos` | CredSSP and Kerberos | [Devolutions/sspi-rs](https://github.com/Devolutions/sspi-rs) `53467da` |
| `paused` | Unfinished work: frame rate chosen from the client's display | |

The first commit is those three projects unmodified, so `git diff <first commit>` shows this project's
changes.

## Build

```bash
cd macrdp-kerberos && cargo build --release
```

`macrdp-kerberos/packaging-kerberos/make-app.sh` builds, signs and installs
`/Applications/macOS RDP Server.app`, **replacing the installed one**; `STAGE_ONLY=1` only builds and signs.
It needs a code signing certificate named `macrdp Kerberos local signing` in the login keychain.

`macrdp-kerberos/packaging-kerberos/start.sh` restarts the installed app. It reads the keytab and the TLS
certificate from `~/Library/Application Support/macOS RDP Server/` (`macrdp.keytab` and `cert/`).

**The keytab is as good as a password. Never commit it.**

## Test

```bash
(cd macrdp-kerberos && cargo test --bin macrdp)
(cd sspi-kerberos && cargo test -p sspi --features network_client,__test-data)
```

## License

MIT OR Apache-2.0, like the projects it is based on. See `LICENSE-MIT` and `LICENSE-APACHE`, and the license
files in each folder for their copyright notices.
