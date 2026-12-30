# macOS RDP Server

An RDP server for macOS that signs people in with Kerberos, or with a password of its own. With Kerberos, the Mac is a service in Active Directory
(`TERMSRV/<Mac's DNS name>`): the client brings a ticket from the domain controller, and the Mac checks it
with the key of its account. No password is typed or stored for the RDP logon, and `mstsc /remoteGuard` works, so
Windows Hello for Business sign-ins do too.
Without Active Directory, choose "A separate password" in the settings.

**Work in progress.** There are no releases yet, and settings may change.

**To share a Mac between several people, start with the [setup guide](docs/setup-guide.md)
([中文](docs/setup-guide.zh.md)).** It sets up the service in `server`. The rest of this page is about the older server for
one person in `macrdp-kerberos`, part of whose code, and whose drivers, that service has too.

| Feature | Status |
| --- | --- |
| The client's Windows Hello or security key, for sites open on the Mac | Works in Safari and Edge |
| The client's USB devices on the Mac (`--enable-usb-redirection`) | WIP: the code comes from macrdp, but it needs Apple's `com.apple.developer.usb.host-controller-interface` entitlement, which this project doesn't have. Not tested here. |

## Layout

| Folder | What it is | Based on |
| --- | --- | --- |
| `server` | The service for several people | This project, with code from `macrdp-kerberos` |
| `macrdp-kerberos` | The server for one person, and the app | [clintcan/macrdp](https://github.com/clintcan/macrdp) `125e4fb` |
| `ironrdp-kerberos` | The RDP protocol | [clintcan/IronRDP](https://github.com/clintcan/IronRDP) `85e4fa1d`, a fork of [Devolutions/IronRDP](https://github.com/Devolutions/IronRDP) |
| `sspi-kerberos` | CredSSP and Kerberos | [Devolutions/sspi-rs](https://github.com/Devolutions/sspi-rs) `53467da` |

The first commit is the three projects that this one is based on, unmodified, so `git diff <first commit>` shows this project's
changes.

## Build

Choose an App ID of your own first, since one belongs to a single developer team:
`echo com.example.macos-rdp-server > app-id` at the top of the repository. Without it, an update takes the App ID of the
installed app.

```bash
cd macrdp-kerberos && cargo build --release
```

`macrdp-kerberos/packaging-kerberos/make-app.sh` builds, signs and installs
`/Applications/macOS RDP Server.app`, **replacing the installed one**; `STAGE_ONLY=1` only builds and signs.
It needs Xcode and a paid Apple Developer account's signing certificate, because the app contains a passkey
provider, a virtual security key (`--security-key`) and touch screen (`--touch`), and camera and microphone extensions;
`PASSKEYS=0` leaves them out. The app's App ID needs the HID Virtual Device capability, which you turn on once under
[Identifiers](https://developer.apple.com/account/resources/identifiers/list) in the developer account.

#### Virtual security key and touch screen without a developer account

macOS starts a program that makes virtual HID devices only with a profile from Apple, or with System Integrity
Protection off. It is your Mac and your choice, but it is a real one: without it, malware that gets administrator rights
can change macOS itself. It also turns off some features, such as Apple Pay and iPhone apps. **Nobody has tested this
way yet**, and macOS may ask for more than this.

1. Start the Mac in recovery, open Terminal from the Utilities menu, run `csrutil disable` and restart.
2. `CODESIGN_IDENTITY=- PASSKEYS=0 VIRTUAL_HID=1 packaging-kerberos/make-app.sh` in `macrdp-kerberos`.
3. Allow the app under Accessibility again after each build.

`csrutil enable` in recovery undoes it; the app then no longer starts until you build it without `VIRTUAL_HID=1`.

### Checks

GitHub runs the tests on Linux. `packaging-kerberos/check.sh` runs them on your Mac and also builds and tries the app,
without installing it.

### Release

`packaging-kerberos/release.sh` makes the disk image for other people's Macs, signed with a Developer ID certificate and
notarized by Apple, with its checksum and a Homebrew cask. It is built with `PASSKEYS=0`: the virtual security key, touch
screen and microphone only have Apple's development entitlements, so they don't run on other Macs. Pushing a tag
`v<version>` does the same on GitHub and makes a draft release; `.github/workflows/release.yml` lists the secrets that
this needs. For `brew install`, put the cask in a repository named `homebrew-<name>`. The settings app looks for a newer
release when asked and opens its page; it doesn't install anything.

## Use

`macrdp-kerberos/packaging-kerberos/start.sh` restarts the installed app. It reads the keytab and the TLS
certificate from `~/Library/Application Support/macOS RDP Server/` (`macrdp.keytab` and `cert/`).
`start-at-login.sh` next to it makes the app start at every login (`start-at-login.sh off` undoes it). With FileVault
on, the disk must be unlocked after a restart before anyone can log in.

macOS has to allow the app to see the screen and to use the keyboard and mouse, both under Privacy & Security in System
Settings. The second is called Accessibility up to macOS 26, Device Control & Data Access in 27.0 to 27.2, and System &
App Protection Override from 27.3. After an update to 27.3 it may have to be allowed again. The support for 27.3 follows
published descriptions and hasn't been tried on it.

### Control, extend or mirror

- **Control** (`--blank-mac-while-connected`): the session is on displays of its own, windows move there, and the Mac's
  screens go black with a line that says the Mac is being used remotely. Someone at the Mac takes it back by holding Esc
  for 2 seconds: the Mac locks, the session ends, and nobody can connect for 30 seconds. If the Mac can't be locked, the
  session goes on, so that the desktop isn't shown. Mirroring between displays has to be off. macOS hides Esc from the
  server while a password field has the focus. The screens go black when the session starts and show the desktop, not
  locked, when it ends normally. With `--lock-on-disconnect` ("Lock the Mac afterwards" in the settings) the Mac locks
  first, as Windows does, and the next session starts at the lock screen, which wants the Mac's password. Try that once
  while you are at the Mac.
- **Extend**: the same without the black screens. This is the default.
- **Mirror**: the session shows the Mac's own screen.

### A separate password

With `--separate-password`, clients sign in with a user name and password that are only for remote connections. The
password isn't the Mac account's and doesn't unlock the Mac. It needs at least 12 characters and is in the file
`password` next to the keytab, which only the Mac user can read. Kerberos logons don't work at the same time. After
repeated wrong passwords from an address, that address has to wait.

### Settings

With `--client-display`, which `start.sh` uses, the client decides the frame rate and pointer size too. RDP
does not carry a refresh rate, so to state one add `alternate shell:s:fps=144` to the `.rdp` file; without it
the rate is what the Mac's display and encoder allow at the client's resolution.

Opening the app shows its settings, which also sit in the menu bar while the server runs: the switches for what is
described here, starting and stopping, and what macOS has yet to allow. They are saved as the server's arguments in
`~/Library/Application Support/macOS RDP Server/arguments`, which `start.sh` reads.

The way to sign in, the password, the keytab, the allowed account, the domain controller and more names to connect to
can be changed there too. Another name needs a DNS record and `setspn -S TERMSRV/<name> <account>` for the account of
the keytab; the keytab stays.
New sign-in settings are checked first, and the previous ones come back unless someone signs in with the new ones
within 10 minutes. This only works while the settings app keeps running. The file before stays next to the new one
as `macrdp.keytab.previous` or `password.previous`.

Without `--kerberos-user`, the account that Platform SSO linked to the Mac user is allowed. That is the Entra user
name; where the account in Active Directory has another name or realm, state it as `--kerberos-user user@REALM`.

Passkeys work in every browser and app: macOS sees the client's authenticator as a security key, and the app's
passkey provider serves what macOS sends it. The provider's socket accepts no other program. The virtual security key
is open to every program, like a real one, so check the site that the prompt on the client shows.

`start.sh` also gives the session a virtual display of its own, at the client's resolution, with the largest
scaling (up to 2x) that leaves room for 1440x900 points, on each of the client's monitors. While a
client is connected it is the main display, with the menu bar and the Dock. With
`--client-display` it runs at the refresh rate of the Mac's display.

It also accepts the client's drives, camera and microphone, which the client has to offer (`drivestoredirect:s:*`,
`camerastoredirect:s:*` and `audiocapturemode:i:1` in the `.rdp` file). The camera and the microphone are
extensions inside the app, which macOS asks to allow once each. Only the server can feed the microphone. Its driver has Apple's development entitlements, so it runs only on Macs registered in the developer
account that signed it.

Sound is as in a Windows session (`--remote-speaker`): while a client takes it, the Mac plays on a speaker called
"Remote Audio". The Mac's own speakers are silent, and the Mac's volume and mute are those of the session. The volume
keys of the client's keyboard change it when the client sends them. Afterwards macOS goes back to the output from
before. An app that is set to a certain output device keeps it, and isn't heard on the client. The speaker is in the
microphone's driver, so without that, as in the downloadable app, the client gets the sound and the Mac's speakers play
too. After an update of the driver macOS can keep the old one running until the Mac restarts.

With `--enable-printer-redirection` ("Printers" in the settings) the client's printers are in the Mac's print dialog
while it is connected (`redirectprinters:i:1` in the `.rdp` file). It is off by default, and the Mac user has to be an
administrator. Windows clients get each page as a picture at 300 dpi in an XPS document, which works without the printer's
driver on the Mac. The page's size and direction go along; two-sided printing and trays are as set on the client. Other
clients get PostScript or PDF. Like any printer of the Mac, it can be reached by the Mac's other accounts. It hasn't been
tried with a real printer yet.

The client's touch screen works too (`--touch`). From macOS 27, apps get up to five real fingers. On older versions, and
in the downloadable app, a tap clicks, a held finger right-clicks, one finger drags and two scroll.

Picture and sound can go over UDP, as with a Windows host. It is experimental and off by default. The switch in the settings
app stands for `--enable-udp-multitransport --udp-migrate-egfx --enable-aac --enable-lossy-audio --adaptive-bitrate`. The
server listens for UDP on the port it uses for TCP, so a firewall has to let both through. Only Remote Desktop Connection on
Windows is known to use it. Other clients, and networks with a delay of 80 ms or more, stay on TCP, and a session goes back to
TCP if UDP stops working.

### Several people on one Mac

Each person can have a Mac account of their own and use the Mac in turns, as on Windows 10 and 11: whoever is at it is
asked before another person gets it. Use the service in `server` for that: see the [setup guide](docs/setup-guide.md).
[several-users.md](macrdp-kerberos/docs/several-users.md) describes the front door that came before it.

### Managed Macs (MDM)

`packaging-kerberos/make-profile.sh <team ID> [<key>=<value> …]` writes a configuration profile for Intune, Jamf and the
like. It allows the app to use the keyboard and mouse and to start at login, and fixes the settings that are named:

| Key | Value |
| --- | --- |
| `Mode` | `control`, `extend` or `mirror` |
| `SignIn` | `kerberos` or `password` |
| `AllowedUser`, `OtherNames`, `DomainController`, `UserName` | Text, as in the settings; empty text means the default |
| `IdleLimit`, `SessionLimit` | Minutes: end a session after that long without input, or that long at all. A message on the desktop says so two minutes before |
| `LockOnDisconnect` (with `Mode` `control`), `MultipleMonitors`, `Clipboard`, `Drives`, `Printers`, `Camera`, `Microphone`, `SecurityKeys`, `Touch` | `true` or `false` |

The settings app shows these greyed out, and the server doesn't start with other values, or with a value that it doesn't
understand. They take effect when the server starts. The person at the Mac still has to allow screen recording, because
Apple doesn't let MDM do that. The profile doesn't bring the keytab or password. It hasn't been tried with an MDM service.

**The keytab is as good as a password. Never commit it or the password file.**

## Test

```bash
(cd macrdp-kerberos && cargo test --bin macrdp)
(cd macrdp-kerberos && packaging-kerberos/check-app.sh "target/macOS RDP Server.app" target/pictures) # after make-app.sh
(cd sspi-kerberos && cargo test -p sspi --features network_client,__test-data)
```

## License

MIT OR Apache-2.0, like the projects it is based on. See `LICENSE-MIT` and `LICENSE-APACHE`, and the license
files in each folder for their copyright notices.
