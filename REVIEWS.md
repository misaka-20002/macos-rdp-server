# Code reviews

## 2026-12-28: cloud review of our changes

Covers this project's changes on top of macrdp, IronRDP and sspi, up to `1be92fb`, without the tests. It reported 10
issues. Each was checked against the code, and all of them were there.

| # | Issue | Result |
|---|---|---|
| 1 | A captured Kerberos request looked new when the unencrypted service name in it was changed | Fixed: the replay cache no longer uses that name. Test added |
| 2 | Any program of the same user could ask for passkey signatures and choose the site shown | Fixed: only the app's passkey provider and the program that Edge starts are accepted, by code signature, and other code can't be loaded into the app. A program that controls Edge itself can still ask |
| 3 | Another change within the 10 minutes cancelled the way back to working sign-in settings | Fixed: the settings and key file that last worked are kept until a logon with the new ones |
| 4 | "Kerberos logon accepted" counted as proof although the logon could still fail | Fixed: the server logs the end of the logon, and only that counts |
| 5 | The default account assumes that the Entra user name matches the Active Directory account | Partly fixed: the Mac can't look the account up, so the errors and the README now say to state it |
| 6 | Smart card credentials were refused after Kerberos had accepted the user | Fixed, with a unit test. Not tried with a real smart card |
| 7 | AltGr+L locked the Mac | Fixed. Test added |
| 8 | Nothing told Edge which program its passkey extension runs | Fixed: the server does. The extension still has to be loaded by hand |
| 9 | The start scripts ignored `APP_DIR` and `BUNDLE_ID` | Fixed: they use the app that they are in |
| 10 | A restart also stopped the browser's helper and plug-in installations | Fixed: only the server is stopped. The helper ends itself when the app is replaced |
