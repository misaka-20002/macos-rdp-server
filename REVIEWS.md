# Code reviews

## 2026-12-28: cloud review of our changes

Covers this project's changes on top of macrdp, IronRDP and sspi, up to `1be92fb`, without the tests. It reported 10
issues. Each was checked against the code, and all of them were there.

| # | Issue | Result |
|---|---|---|
| 1 | A captured Kerberos request looked new when the unencrypted service name in it was changed | Fixed: the replay cache no longer uses that name. Test added |
| 2 | Any program of the same user could ask for passkey signatures and choose the site shown | Partly fixed: the socket accepts only the app's passkey provider, by code signature. With `--security-key`, macOS sees an ordinary FIDO2 key, which serves every browser and app, so any program can still ask it, as with a real key. Every signature needs the user's gesture on the client |
| 3 | Another change within the 10 minutes cancelled the way back to working sign-in settings | Fixed: the settings and key file that last worked are kept until a logon with the new ones |
| 4 | "Kerberos logon accepted" counted as proof although the logon could still fail | Fixed: the server logs the end of the logon, and only that counts |
| 5 | The default account assumes that the Entra user name matches the Active Directory account | Partly fixed: the Mac can't look the account up, so the errors and the README now say to state it |
| 6 | Smart card credentials were refused after Kerberos had accepted the user | Fixed, with a unit test. Not tried with a real smart card |
| 7 | AltGr+L locked the Mac | Fixed. Test added |
| 8 | Nothing told Edge which program its passkey extension runs | No longer applies: the extension was removed, because the virtual security key serves Edge too |
| 9 | The start scripts ignored `APP_DIR` and `BUNDLE_ID` | Fixed: they use the app that they are in |
| 10 | A restart also stopped the browser's helper and plug-in installations | Fixed: only the server is stopped |

## 2026-12-30: cloud review of the main service

Covers the security code of `server/` and what it shares with `macrdp-kerberos`, as far as it was new, up to `96f4e5d`.
Not covered: clipboard, drives, printers, the capture and the check. It reported 10 issues. Each was checked against the
code, and all of them were there.

| # | Issue | Result |
|---|---|---|
| 1 | A client that left while its account was looked up came back without a connection, and its desktop could be unlocked at the Mac | Fixed: only clients that still wait are let in, and only for the connection service that asked. Test added |
| 2 | The login card stayed in the reader when somebody else logged in at the Mac | Fixed. Test added |
| 3 | A person without processes counted as logged in | Fixed: "none" and "can't tell" are told apart |
| 4 | A client that can't show pictures kept its place and couldn't be sent away | Fixed: it has to leave after 20 seconds, or when the manager says so. Test added |
| 5 | An update by an administrator without a local account left the service off | Fixed: the home folder is looked up before the service stops, and may be missing |
| 6 | The certificate ended after a year | Fixed: it lasts two years and is renewed, with the same key, at a start in its last 120 days. Test added |
| 7 | Accounts of a network directory were always refused | Fixed as far as the rights go. Not tried with such an account |
| 8 | Private files were cut off after 64 KiB | Fixed: up to 1 MiB, and an error beyond. Test added |
| 9 | The check failed on Macs with many accounts | Fixed: answers can have 1 MiB |
| 10 | An account made after the installation had no log of its agent | Fixed: "add" makes it, and others log in their own `~/Library/Logs/macrdp-agent.log` |

## 2026-12-30: review of the rest of the main service

Covers what the cloud review above left out, up to `c11e6cf`: clipboard, drives, printers, sound, microphone, camera,
the capture, the check and the setup window, and the fixes of that review. Read in full, by Claude Code.

| # | Issue | Result |
|---|---|---|
| 1 | After two changes of the desktop within 10 seconds, a paste could get the content of an earlier one | Fixed: answers that are still owed add up. Test added |
| 2 | A printer that the client announced again got XPS without being told | Fixed: the client is told again. Not tried with a real client |
| 3 | A drive that was unplugged from the client stayed on the Mac as a volume with errors | Fixed: drives and printers that the client removes go away. Tests added. Not tried with a real client |
