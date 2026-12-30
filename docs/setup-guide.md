# Setup guide

[中文](setup-guide.zh.md)

This guide starts from nothing. At the end several people share one Mac with their own Active Directory (AD) accounts and Windows' Remote Desktop Connection (mstsc). Each sees their own Mac desktop, one person at a time.

Replace the names in the examples with your own:

| Example | What it is |
|---|---|
| `EXAMPLE.COM`, `EXAMPLE` | The domain, and its short name |
| `mac.example.com` | The name of the Mac that clients connect to |
| `svc-macrdp` | The service account that stands for the Mac |
| `ann@EXAMPLE.COM`, `ann` | A person's domain account and Mac account |

> **Work in progress.** So far this has only been in use on one Mac, with macOS 27.3.1, that was upgraded from the older server. Nobody has gone through a whole installation from nothing on a real Mac yet. For the first setup, make sure that someone can get to the Mac, or keep another way in.

## 1. What you need

**The Mac**

- macOS 14 or later. Touch with several fingers needs macOS 27.
- All of Xcode, not only its command line tools, and [Rust](https://rustup.rs).
- An Apple developer certificate in the keychain (Developer ID Application or Apple Development). Make one in Xcode → Settings → Accounts.
- An administrator account, and a Mac account of their own for everyone who shares the Mac.
- Mains power, and a network cable if possible.

**The domain**

- An on-premises AD domain, and the right to create accounts and set SPNs. Entra ID without AD isn't enough.
- The Mac reaches port 88 of a domain controller. It doesn't have to join the domain.
- The clocks of the Mac and the domain controller differ by 5 minutes at most.

**The clients**

- Windows PCs that reach a domain controller, and people who log on with domain accounts.
- They reach TCP port 3389 of the Mac. This service doesn't use UDP.

Without AD this service can't be used. One person alone can use the older server instead: see "A separate password" in the [README](../README.md).

## 2. On the domain controller

Run these commands in PowerShell **as an administrator** on a domain controller.

**2.1 DNS**

Add an A record for `mac.example.com` with the address of the Mac, which should be a fixed one.

**2.2 The service account**

Make an ordinary user account for this Mac only. Don't use a person's. Type any long password: the next step replaces it with a random one.

```powershell
New-ADUser -Name svc-macrdp -SamAccountName svc-macrdp -Enabled $true -PasswordNeverExpires $true -KerberosEncryptionType AES256 -AccountPassword (Read-Host -AsSecureString "Password")
```

The service only takes AES256 keys, so don't leave out `-KerberosEncryptionType AES256`.

**2.3 The keytab**

The keytab is the file with the key that the Mac checks clients with.

```powershell
ktpass /princ TERMSRV/mac.example.com@EXAMPLE.COM /mapuser EXAMPLE\svc-macrdp /crypto AES256-SHA1 /ptype KRB5_NT_PRINCIPAL /pass +rndPass /out macrdp.keytab
```

- Write `TERMSRV` and the domain after `@` in capitals, and the name of the Mac in small letters.
- Answer `y` if it asks whether to reset the account's password.
- The command gives the account a random password and adds the SPN to it. **Each time you run it again, the keytab from before stops working.** So it does when the account's password is changed.
- Put only one name into a keytab.

Check that the SPN is there:

```powershell
setspn -L svc-macrdp
```

It should list `TERMSRV/mac.example.com`.

**2.4 More names (optional)**

If clients also connect to another name, give it a DNS record and an SPN. The keytab stays:

```powershell
setspn -S TERMSRV/othername.example.com svc-macrdp
```

To connect to the short name (`mac`), add `TERMSRV/mac` in the same way.

**2.5 Take the keytab to the Mac**

> **The keytab is as good as a password.** Whoever has it can log on to this Mac as any user of the domain. Send it encrypted, not by mail or chat. After the installation, delete the copies on the domain controller, on USB sticks and in the Downloads folder.

## 3. Build on the Mac

There is nothing to download yet, so you build it yourself.

```bash
git clone https://github.com/misaka-20002/macos-rdp-server.git
```

```bash
cd macos-rdp-server
```

**3.1 An App ID of your own**

An App ID belongs to one developer team, so the repository has none, and you choose your own. Write it like a domain name backwards. Don't change it later, or macOS takes the app for another one and wants its permissions again:

```bash
echo com.example.macos-rdp-server > app-id
```

The full app of the next step also needs a capability: register this App ID under [Identifiers](https://developer.apple.com/account/resources/identifiers/list) on the developer site, with **HID Virtual Device** ticked. Xcode registers the rest by itself.

**3.2 The app "macOS RDP Server"**

It brings the drivers for the speaker, microphone, camera, passkeys and touch screen that the service uses. **Install it before you build the service**, which takes its provisioning profile from it.

```bash
macrdp-kerberos/packaging-kerberos/make-app.sh
```

The full app needs a paid Apple Developer account. Without one, or if signing makes the build fail, build it without the drivers:

```bash
PASSKEYS=0 macrdp-kerberos/packaging-kerberos/make-app.sh
```

Then there is no microphone, camera or passkey, fingers act as the mouse, and the Mac's own speakers play too. Picture, keyboard, mouse, clipboard, drives, printers and sound work as well as with them.

The app also contains the older server for one person. **You don't need its "Start", and shouldn't let it start at login**: it would take port 3389.

**3.3 The service and its setup window**

```bash
server/trial.sh build
```

## 4. Install on the Mac

Open the setup window:

```bash
open "server/target/main-service/macOS RDP Setup.app"
```

**4.1 Fill it in and install**

| Field | What to put there |
|---|---|
| Names for clients | `mac.example.com`. Separate several names with commas |
| Port | `3389` for a new installation. If the older front door for several people is installed, leave `3393` for now and see 4.5 |
| Domain controller | Usually nothing: DNS finds it. Otherwise the name of one |
| Keytab | The file from step 2 |

Click "Install…" and enter an administrator's password. If macOS asks whether to accept network connections, choose "Allow".

**4.2 Permissions**

In System Settings → Privacy & Security, turn on **macOS RDP Server** in both of these:

- **Screen & System Audio Recording**
- **Accessibility**. It is called Device Control & Data Access in macOS 27.0 to 27.2, and System & App Protection Override from 27.3

Once for each Mac is enough, for all accounts. Then click "Check Again" in the setup window.

**4.3 Speaker, microphone and camera (optional)**

Open `/Applications/macOS RDP Server.app`, click "Install" for each under "Plug-ins", and allow them in System Settings when asked.

**4.4 Keys as on Windows (optional)**

To have Ctrl+C and Ctrl+V act as ⌘C and ⌘V, and to turn on shortcuts such as Win+E, run these two and then click "Apply…" in the setup window. A settings file that is already there stays as it is.

```bash
mkdir -p ~/"Library/Application Support/macOS RDP Server"
```

```bash
cp -n "/Applications/macOS RDP Server.app/Contents/Resources/default-arguments" ~/"Library/Application Support/macOS RDP Server/arguments"
```

This counts for everyone. It is taken from the Mac account that clicks "Apply…".

**4.5 Coming from the older front door**

You only need this if `front-door.sh` was installed before. Connect on port 3393 until you are content, then click "Take Over…" under "The usual port, 3389" in the setup window, and connect again on 3389. If nobody gets to a desktop in 10 minutes, the front door comes back by itself.

## 5. Let people connect

**5.1 Mac accounts**

Make an account for each person in System Settings → Users & Groups. A standard account will do. Only people who use the client's printers have to be administrators.

Don't use the user ID of a deleted account again: we saw the first login to such an account stop at an empty desktop. If need be, choose an ID yourself that was never used:

```bash
sudo sysadminctl -addUser ann -fullName "Ann" -UID 510 -password -
```

**5.2 Their domain accounts**

Under "Let someone connect" in the setup window, choose the Mac account `ann`, enter the domain account `ann@EXAMPLE.COM` and click "Add…".

> A Mac account with Platform SSO belongs to its domain account by itself. **Administrators among them can connect without being added.**

**5.3 Login cards (recommended)**

macOS wants the Mac's password to unlock a desktop: a domain account isn't enough. A login card is a smart card in software that does this step for its person.

First install the reader, once for each Mac:

```bash
macrdp-kerberos/packaging/install-ifd-handler.sh --no-usb
```

Then click "Make Card…" next to the account under "Check" in the setup window. A PIN shows at the bottom of the window. Type it when macOS asks for a PIN, which it only does on the desktop that is on the Mac's screen.

The keys of the cards are in a folder that only root can read. Whoever can read them can log in to these Mac accounts.

**5.4 The first login**

At their first connection, and after the Mac was restarted or they logged out, people type the Mac's password once at its login window. The card only brings back a desktop that is running. A new account shows macOS's Setup Assistant first.

macOS may ask at the login window whether the screen may be recorded. Choose "Allow".

## 6. Check

There should be no red cross under "Check" in the setup window. In the Terminal:

```bash
server/trial.sh check
```

A yellow sign doesn't keep anyone from connecting. It says, for example, that FileVault is on or that the Mac goes to sleep ("Fix…" turns that off).

## 7. Connect from Windows

1. Open Remote Desktop Connection (`mstsc`) and enter `mac.example.com`. **Use the name, not the IP address**: Kerberos goes by names.
2. Tick the devices to use under Show Options → Local Resources:

| To use | Where | In an `.rdp` file |
|---|---|---|
| Clipboard, and copying files | Clipboard | `redirectclipboard:i:1` |
| Drives | More → Drives | `drivestoredirect:s:*` |
| Printers | Printers | `redirectprinters:i:1` |
| Microphone | Remote audio → Settings → Record from this computer | `audiocapturemode:i:1` |
| Camera | More → Video capture devices | `camerastoredirect:s:*` |
| Passkeys and security keys | More → WebAuthn | `redirectwebauthn:i:1` |

For USB sticks that are plugged in later, also tick "Drives that I plug in later" under Drives.

3. Click "Connect" and log on with the domain account.

To use the account that is logged on to Windows, also with Windows Hello for Business, and type no password:

```bat
mstsc /remoteGuard /v:mac.example.com
```

The Mac's certificate is self-signed. If there is a warning about it at the first connection, compare the fingerprint before you accept. The Mac shows it with:

```bash
sudo openssl x509 -noout -fingerprint -sha256 -in "/Library/Application Support/macrdp-main-service/private/cert/cert.pem"
```

## 8. Everyday use

- **To leave**, just close the window. The desktop locks at once, and the programs go on running.
- **If another person uses the Mac**, a page says so, and you can ask them for it. They have 30 seconds, and no answer is a yes. Their programs go on running.
- **To update**, quit the setup window, run `git pull`, build again as in step 3 (only 3.3 if the app didn't change), open the setup window and click "Update…". Everyone is disconnected. The port, names, keytab, certificate and list of people stay.
- **Restarting the Mac:** with FileVault on, someone has to type a password at the Mac itself before anyone can connect again. Don't restart it when nobody is there, and mind automatic updates.
- **To stop someone from connecting**, take a standard account out of the group for remote users:

  ```bash
  sudo dseditgroup -o edit -d ann -t user macrdp_remote_users
  ```

  Administrators have the right without the group. Delete their line in the list, or with Platform SSO turn off the account or make it a standard one.

  ```bash
  sudo nano "/Library/Application Support/macrdp-main-service/users"
  ```

  Both count from the next connection. To disconnect someone who is connected right now, click "Apply…" in the setup window.

## 9. When something doesn't work

Look at "Check" in the setup window first. It says what is wrong and what to do.

| What you see | What it may be |
|---|---|
| The client doesn't find the Mac | The DNS record; the Mac sleeps; it was restarted and nobody typed the FileVault password; a firewall blocks port 3389 |
| The logon is refused, or asks for the password again and again | You used the IP address; the name has no SPN or isn't in "Names for clients"; the client doesn't reach a domain controller |
| "No domain controller … answers" in the check | The Mac doesn't use the DNS server of the domain, or doesn't reach port 88. You can also name one under "Domain controller" |
| "The domain … refuses this Mac's keytab" | The service account's password was changed, the account is turned off, or `ktpass` was run again. Do 2.3 again and choose the new keytab |
| The connection service can't start, because the keytab has no AES256 key | `ktpass` ran without `/crypto AES256-SHA1` |
| The clock is off by more than 5 minutes | Have it set automatically in System Settings → General → Date & Time |
| "You can't use this Mac" | The domain account has no Mac account, or that one may not log on remotely: see 5.2 |
| The Mac's password is needed each time | There is no login card or no reader: see 5.3 |
| After a change between the old and the new service, mstsc says that the certificate is unexpected (0x907) | They have different certificates. Close mstsc, connect again and compare the fingerprint |
| No picture, or no input | A permission is missing: see 4.2. A big update of macOS may want them again |

The logs are in `/Library/Logs/macrdp-main-service/`, with times in UTC:

| File | What is in it |
|---|---|
| `connection.log` | Connections and logons |
| `manager.log` | Who uses the Mac, changes between people, unlocking |
| `agent-<user ID>.log` | That person's desktop. `agent-0.log` is the login window |

> The logs have names of accounts and hosts in them, and maybe logon tickets. Take those out before you post anything in public.

## 10. Going back, and removing it

- **Back to the older front door:** "Go Back…" in the setup window.
- **To remove the service**, first take back each person's login card:

  ```bash
  sudo "/Library/Application Support/macrdp-main-service/manager" card unpair ann
  ```

  Then click "Remove…" in the setup window, and at last remove the reader:

  ```bash
  macrdp-kerberos/packaging/install-ifd-handler.sh --uninstall
  ```

  The logs stay. If the Mac isn't used any more, also turn off or delete the account `svc-macrdp` in the domain.

## See also

- [ktpass](https://learn.microsoft.com/en-us/windows-server/administration/windows-commands/ktpass), [setspn](https://learn.microsoft.com/en-us/previous-versions/windows/it-pro/windows-server-2012-r2-and-2012/cc731241(v=ws.11)), [properties of RDP files](https://learn.microsoft.com/en-us/azure/virtual-desktop/rdp-properties)
- How the service is built: [server/README.md](../server/README.md)
