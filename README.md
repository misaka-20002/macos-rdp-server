# macOS RDP Server

Makes a Mac a Remote Desktop host like a Windows PC. Several people share it, each with their own account and their own
Mac desktop, one at a time. They connect with Remote Desktop Connection (`mstsc`).

**To set it up, follow the [setup guide](docs/setup-guide.md) ([中文](docs/setup-guide.zh.md)).**

**Work in progress.** There are no releases yet, and settings may change.

- **Logon:** with accounts in Active Directory, by Kerberos only. The Mac has a computer account in the domain, which the
  Admin Console makes. macOS itself doesn't join. `mstsc /remoteGuard` works, so Windows Hello for Business does too.
- **Without a domain:** a switch in the Admin Console changes to local logon, with the name of the Mac account and a remote
  password, by NTLM. That is weaker, so not for the open internet. Not tried with the real `mstsc` yet.
- **Changing over:** whoever comes sees a page, and can ask the person who uses the Mac for it. Programs keep running.
- **On the desktop:** the size of the client's window, its pointer shapes, keyboard, mouse and touch screen, clipboard with
  files, sound, and the client's drives, printers, microphone, camera, passkeys and security keys.
- **Several monitors:** with "Use all my monitors" in mstsc, the Mac has a display for each of them. Not tried on a Mac yet.
- **Not there:** the client's smart cards and USB devices.
- **Updates:** if nobody gets to a desktop within 10 minutes, the version from before comes back by itself.

What it protects and how is in [SECURITY.md](docs/SECURITY.md) (Chinese).

## Layout

| Folder | What it is | Based on |
| --- | --- | --- |
| `server` | The service for several people | This project, with code from `macrdp-kerberos` |
| `macrdp-kerberos` | The [older server for one person](macrdp-kerberos/docs/single-user-server.md), whose code and drivers `server` uses | [clintcan/macrdp](https://github.com/clintcan/macrdp) `125e4fb` |
| `ironrdp-kerberos` | The RDP protocol | [clintcan/IronRDP](https://github.com/clintcan/IronRDP) `85e4fa1d`, a fork of [Devolutions/IronRDP](https://github.com/Devolutions/IronRDP) |
| `sspi-kerberos` | CredSSP and Kerberos | [Devolutions/sspi-rs](https://github.com/Devolutions/sspi-rs) `53467da` |

The first commit is the three projects that this one is based on, unmodified, so `git diff <first commit>` shows this project's
changes.

## Build and test

The [setup guide](docs/setup-guide.md#3-build-on-the-mac) says how to build. [server/README.md](server/README.md) is for
developers. GitHub runs the tests on Linux.

```bash
(cd server && cargo test --locked --workspace)
(cd macrdp-kerberos && cargo test --locked --bin macrdp)
(cd sspi-kerberos && cargo test -p sspi --features network_client,__test-data)
```

### Without a paid developer account

A certificate of your own is enough for everything but the drivers (speaker, microphone, camera, passkeys, touch screen).
Those also need macOS's protections turned off:
[how, and what it costs](docs/setup-guide.md#3-build-on-the-mac) is in section 3.3. Nobody has tested either yet.

## License

The project as a whole, and `server`, `docs` and everything else outside the three folders below, is under the GNU General
Public License, version 3 only: see [LICENSE](LICENSE). Whoever passes on a changed version, or an app built from it, has to
offer its source under the same license.

`macrdp-kerberos`, `ironrdp-kerberos` and `sspi-kerberos` come from other projects and stay under MIT OR Apache-2.0, with our
changes to them. Their license files have the copyright notices, which also count for the code from `macrdp-kerberos` that
`server` uses. What was published here before the change can still be used under MIT OR Apache-2.0.
