# macOS RDP Server

Makes a Mac a Remote Desktop host like a Windows PC. Several people share it, each with their own account in Active
Directory and their own Mac desktop, one at a time. They connect with Remote Desktop Connection (`mstsc`).

**To set it up, follow the [setup guide](docs/setup-guide.md) ([中文](docs/setup-guide.zh.md)).**

**Work in progress.** There are no releases yet, and settings may change.

- **Logon:** Kerberos only. The Mac has a computer account in the domain, which the setup window makes. macOS itself
  doesn't join. `mstsc /remoteGuard` works, so Windows Hello for Business does too.
- **Changing over:** whoever comes sees a page, and can ask the person who uses the Mac for it. Programs keep running.
- **On the desktop:** the size of the client's window, its pointer shapes, keyboard, mouse and touch screen, clipboard with
  files, sound, and the client's drives, printers, microphone, camera, passkeys and security keys.
- **Several monitors:** with "Use all my monitors" in mstsc, the Mac has a display for each of them. Not tried on a Mac yet.
- **Not there:** UDP, the client's smart cards and USB devices, and logons without Active Directory.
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

### Touch screen without a developer account

macOS starts a program that makes virtual HID devices only with a profile from Apple, or with System Integrity
Protection off. It is your Mac and your choice, but it is a real one: without it, malware that gets administrator rights
can change macOS itself. It also turns off some features, such as Apple Pay and iPhone apps. **Nobody has tested this
way yet**, and macOS may ask for more than this.

1. Start the Mac in recovery, open Terminal from the Utilities menu, run `csrutil disable` and restart. With FileVault on,
   somebody has to be at the Mac for that.
2. Build with `DRIVERS=0 VIRTUAL_HID=1 server/trial.sh build`.

`csrutil enable` in recovery undoes it. Build without `VIRTUAL_HID=1` and update before that, because the desktop part
doesn't start otherwise.

## License

MIT OR Apache-2.0, like the projects it is based on. See `LICENSE-MIT` and `LICENSE-APACHE`, and the license
files in each folder for their copyright notices.
